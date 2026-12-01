/**
 * Core evaluation framework.
 *
 * Provides evaluation orchestration, result aggregation, and standardized interfaces
 * for measuring agent performance across multiple dimensions.
 *
 * Example:
 * ```typescript
 * const evaluator = new Evaluator(agent, [new AccuracyMetric()]);
 * const result = await evaluator.evaluate(testCases);
 * console.log(`Success rate: ${result.successRate}`);
 * ```
 */

import { Agent, Message, createMessage } from '../core/interfaces';
import { Metric } from './quality-metrics';

/**
 * Test case for evaluation.
 */
export interface TestCase {
  /** Input to the agent */
  input: string;
  /** Expected output (optional) */
  expected?: string;
  /** Additional metadata */
  metadata?: Record<string, unknown>;
}

/**
 * Results from an evaluation run.
 *
 * Contains metrics, metadata, and analysis of agent performance.
 */
export interface EvaluationResult {
  /** Unique evaluation identifier */
  evaluationId: string;
  /** Name of agent being evaluated */
  agentName: string;
  /** Timestamp when evaluation started */
  timestamp: Date;

  /** Raw metric measurements */
  metrics: Record<string, number[]>;
  /** Aggregated metric statistics */
  aggregatedMetrics: Record<string, Record<string, number>>;

  /** Context information */
  contextLength?: number;
  compressedLength?: number;
  compressionRatio?: number;

  /** Quality scores */
  accuracy?: number;
  qualityScore?: number;

  /** Performance metrics */
  avgLatencyMs?: number;
  p95LatencyMs?: number;

  /** Test results */
  totalTests: number;
  passedTests: number;
  failedTests: number;
  /**
   * Cases with no `expected` to check against: neither passed nor failed, and
   * excluded from {@link getSuccessRate} (#827). Optional so results built by hand
   * keep compiling; absent means 0.
   */
  unmeasuredTests?: number;

  /** Additional metadata */
  metadata: Record<string, unknown>;
}

/**
 * Calculate success rate from evaluation result, over the measured tests.
 *
 * Unmeasured tests (no `expected`) are excluded rather than counted as passes, so a
 * run in which nothing was measured reports 0.0, with `unmeasuredTests` saying why.
 *
 * @param result Evaluation result
 * @returns Success rate (0.0 to 1.0)
 */
export function getSuccessRate(result: EvaluationResult): number {
  const measured = result.totalTests - (result.unmeasuredTests ?? 0);
  if (measured <= 0) {
    return 0.0;
  }
  return result.passedTests / measured;
}

/**
 * Convert evaluation result to plain object.
 *
 * @param result Evaluation result
 * @returns Plain object representation
 */
export function resultToDict(result: EvaluationResult): Record<string, unknown> {
  return {
    evaluationId: result.evaluationId,
    agentName: result.agentName,
    timestamp: result.timestamp.toISOString(),
    metrics: result.metrics,
    aggregatedMetrics: result.aggregatedMetrics,
    contextLength: result.contextLength,
    compressedLength: result.compressedLength,
    compressionRatio: result.compressionRatio,
    accuracy: result.accuracy,
    qualityScore: result.qualityScore,
    avgLatencyMs: result.avgLatencyMs,
    p95LatencyMs: result.p95LatencyMs,
    totalTests: result.totalTests,
    passedTests: result.passedTests,
    failedTests: result.failedTests,
    unmeasuredTests: result.unmeasuredTests ?? 0,
    successRate: getSuccessRate(result),
    metadata: result.metadata,
  };
}

/**
 * Core evaluation orchestrator.
 *
 * Runs test cases against an agent, collects metrics, and aggregates results.
 * Supports custom metrics and flexible test case formats.
 *
 * Example:
 * ```typescript
 * const evaluator = new Evaluator(myAgent, [
 *   new AccuracyMetric(),
 *   new LatencyMetric(),
 * ]);
 *
 * const testCases = [
 *   { input: 'What is 2+2?', expected: '4' },
 *   { input: 'What is the capital of France?', expected: 'Paris' },
 * ];
 *
 * const result = await evaluator.evaluate(testCases);
 * console.log(`Accuracy: ${result.accuracy}`);
 * console.log(`Avg Latency: ${result.avgLatencyMs}ms`);
 * ```
 */
export class Evaluator {
  private agent: Agent;
  private metrics: Metric[];
  private sessionId: string;

  /**
   * Create a new evaluator.
   *
   * @param agent Agent to evaluate
   * @param metrics List of metrics to collect (optional)
   * @param sessionId Session identifier (optional, auto-generated if not provided)
   */
  constructor(agent: Agent, metrics: Metric[] = [], sessionId?: string) {
    this.agent = agent;
    this.metrics = metrics;
    this.sessionId = sessionId || `eval-${Date.now()}`;
  }

  /**
   * Evaluate agent on test cases.
   *
   * Runs each test case through the agent, collects metrics, and aggregates results.
   *
   * @param testCases Array of test cases to evaluate
   * @param evaluationId Optional evaluation identifier
   * @returns Evaluation result with metrics and statistics
   */
  async evaluate(
    testCases: TestCase[],
    evaluationId?: string
  ): Promise<EvaluationResult> {
    const evalId = evaluationId || this.generateEvaluationId();

    const result: EvaluationResult = {
      evaluationId: evalId,
      agentName: this.agent.name,
      timestamp: new Date(),
      metrics: {},
      aggregatedMetrics: {},
      totalTests: testCases.length,
      passedTests: 0,
      failedTests: 0,
      unmeasuredTests: 0,
      metadata: {},
    };

    // Every measurement, NaN (unmeasured) included, so each metric's aggregate can
    // count what it excluded. result.metrics keeps measured values only, so it stays
    // finite (JSON.stringify would turn a NaN into null).
    const allMeasurements: Record<string, number[]> = {};

    // Initialize metric arrays
    for (const metric of this.metrics) {
      result.metrics[metric.name] = [];
      allMeasurements[metric.name] = [];
    }
    let unmeasuredTests = 0;

    // Track latencies for performance metrics
    const latencies: number[] = [];

    // Evaluate each test case
    for (const testCase of testCases) {
      const inputMsg = createMessage('user', testCase.input);

      // Measure latency
      const startTime = Date.now();
      let outputMsg: Message;

      try {
        outputMsg = await this.agent.process(inputMsg);
        const latency = Date.now() - startTime;
        latencies.push(latency);

        // Collect metrics
        const context: Record<string, unknown> = {
          expected: testCase.expected,
          sessionId: this.sessionId,
          ...testCase.metadata,
        };

        for (const metric of this.metrics) {
          const value = await metric.measure(
            this.agent,
            inputMsg,
            outputMsg,
            context
          );
          allMeasurements[metric.name].push(value);
          if (!Number.isNaN(value)) {
            result.metrics[metric.name].push(value);
          }

          // Track pass/fail for accuracy-like metrics
          if (metric.name === 'accuracy') {
            if (Number.isNaN(value)) {
              unmeasuredTests++;
            } else if (value === 1.0) {
              result.passedTests++;
            }
          }
        }

        // If no accuracy metric, use simple validation
        if (!this.metrics.some(m => m.name === 'accuracy')) {
          const passed = this.checkTest(outputMsg, testCase);
          if (passed === undefined) {
            unmeasuredTests++;
          } else if (passed) {
            result.passedTests++;
          }
        }
      } catch (error) {
        result.failedTests++;
        // Continue with other test cases
      }
    }

    // Calculate failed tests: whatever was measured and did not pass
    result.unmeasuredTests = unmeasuredTests;
    result.failedTests = result.totalTests - result.passedTests - unmeasuredTests;

    // Aggregate metrics
    for (const metric of this.metrics) {
      result.aggregatedMetrics[metric.name] = metric.aggregate(allMeasurements[metric.name]);
    }

    // Calculate performance metrics
    if (latencies.length > 0) {
      result.avgLatencyMs = latencies.reduce((a, b) => a + b, 0) / latencies.length;

      // Calculate P95 latency
      const sortedLatencies = [...latencies].sort((a, b) => a - b);
      const p95Index = Math.floor(sortedLatencies.length * 0.95);
      result.p95LatencyMs = sortedLatencies[p95Index];
    }

    // Set convenience fields from aggregated metrics
    if (result.aggregatedMetrics['accuracy']) {
      result.accuracy = result.aggregatedMetrics['accuracy'].mean;
    }
    if (result.aggregatedMetrics['quality_score']) {
      result.qualityScore = result.aggregatedMetrics['quality_score'].mean;
    }

    return result;
  }

  /**
   * Evaluate agent on a single test case.
   *
   * @param inputMessage Input message
   * @param expectedOutput Expected output (optional)
   * @returns Map of metric names to scores
   */
  async evaluateSingle(
    inputMessage: Message,
    expectedOutput?: string
  ): Promise<Record<string, number>> {
    const outputMessage = await this.agent.process(inputMessage);
    const scores: Record<string, number> = {};

    const context: Record<string, unknown> = {
      expected: expectedOutput,
      sessionId: this.sessionId,
    };

    for (const metric of this.metrics) {
      scores[metric.name] = await metric.measure(
        this.agent,
        inputMessage,
        outputMessage,
        context
      );
    }

    return scores;
  }

  /**
   * Check if a test case passed (simple validation).
   *
   * @param output Agent output message
   * @param testCase Test case with expected output
   * @returns True if test passed, false if it failed, undefined if there was no
   *   expected to check against (unmeasured). A missing expected used to count as a
   *   pass, so a run that never set one scored a perfect success rate (#827).
   */
  private checkTest(output: Message, testCase: TestCase): boolean | undefined {
    if (testCase.expected === undefined || testCase.expected === null) {
      return undefined;
    }

    const actualLower = String(output.content).toLowerCase();
    const expectedLower = testCase.expected.toLowerCase();

    // Check if expected is contained in actual
    return actualLower.includes(expectedLower);
  }

  /**
   * Generate a unique evaluation ID.
   *
   * @returns Unique identifier string
   */
  private generateEvaluationId(): string {
    return `eval-${Date.now()}-${Math.random().toString(36).substr(2, 9)}`;
  }

  /**
   * Get the session ID.
   *
   * @returns Session identifier
   */
  getSessionId(): string {
    return this.sessionId;
  }

  /**
   * Get the agent being evaluated.
   *
   * @returns Agent instance
   */
  getAgent(): Agent {
    return this.agent;
  }

  /**
   * Get the metrics being collected.
   *
   * @returns Array of metrics
   */
  getMetrics(): Metric[] {
    return this.metrics;
  }
}

/**
 * Helper function to evaluate an agent on test cases.
 *
 * Convenience wrapper around Evaluator class.
 *
 * @param agent Agent to evaluate
 * @param testCases Test cases to run
 * @param metrics Metrics to collect (optional)
 * @returns Evaluation result
 */
export async function evaluateAgent(
  agent: Agent,
  testCases: TestCase[],
  metrics?: Metric[]
): Promise<EvaluationResult> {
  const evaluator = new Evaluator(agent, metrics);
  return evaluator.evaluate(testCases);
}
