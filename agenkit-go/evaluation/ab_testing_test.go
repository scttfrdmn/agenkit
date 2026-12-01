package evaluation

import (
	"context"
	"fmt"
	"testing"

	"github.com/scttfrdmn/agenkit/agenkit-go/agenkit"
)

// cannedAgent answers every prompt with the same reply.
type cannedAgent struct {
	reply string
}

func (a *cannedAgent) Name() string { return "canned" }

func (a *cannedAgent) Capabilities() []string { return []string{"canned"} }

func (a *cannedAgent) Introspect() *agenkit.IntrospectionResult {
	return agenkit.DefaultIntrospectionResult(a)
}

func (a *cannedAgent) Process(_ context.Context, _ *agenkit.Message) (*agenkit.Message, error) {
	return &agenkit.Message{Role: "agent", Content: a.reply}, nil
}

// failingAgent returns (nil, err), which is what every Agent in this repo does on
// failure. ContentString dereferences its receiver, so any unguarded read of the
// response panics.
type failingAgent struct{}

func (a *failingAgent) Name() string { return "failing" }

func (a *failingAgent) Capabilities() []string { return []string{"failing"} }

func (a *failingAgent) Introspect() *agenkit.IntrospectionResult {
	return agenkit.DefaultIntrospectionResult(a)
}

func (a *failingAgent) Process(_ context.Context, _ *agenkit.Message) (*agenkit.Message, error) {
	return nil, fmt.Errorf("upstream is down")
}

func newTest(control, treatment agenkit.Agent) *ABTest {
	return NewABTest("t", control, treatment, nil, SignificanceLevel005, TestTypeTTest)
}

// TestABTestScoresCorrectButVerboseAgent covers the docs/DEFAULTS.md contract at the
// A/B scoring site: Expected is a fragment to find, so an agent answering in prose
// must score 1.0. Every benchmark in this package stores fragments ("4", "Paris",
// ALPHA-0000-OMEGA), so getting this wrong makes A/B runs over the package's own data
// measure nothing (#822).
func TestABTestScoresCorrectButVerboseAgent(t *testing.T) {
	cases := []map[string]interface{}{
		{"input": "What is 2+2?", "expected": "4"},
		{"input": "What is 3+1?", "expected": "4"},
	}

	ab := newTest(&cannedAgent{reply: "Well, the answer is 4."}, &cannedAgent{reply: "No idea."})
	results, err := ab.Run(cases, 0, false)
	if err != nil {
		t.Fatalf("Run: %v", err)
	}

	got := results["accuracy"]
	if got.ControlVariant.Mean() != 1.0 {
		t.Errorf("verbose-but-correct control mean = %v, want 1.0", got.ControlVariant.Mean())
	}
	if got.TreatmentVariant.Mean() != 0.0 {
		t.Errorf("wrong treatment mean = %v, want 0.0", got.TreatmentVariant.Mean())
	}
}

// TestABTestScoringIsUnicodeAware pins the bug this replaced. The old hand-rolled
// stringToLower built its buffer with make([]rune, len(s)) — byte length — while
// ranging by byte offset, so every multi-byte rune left NUL padding:
//
//	"ПАРИЖ"   -> "П\x00А\x00Р\x00И\x00Ж\x00"
//	"Ähnlich" -> "Ä\x00hnlich"
//
// A Cyrillic or umlauted Expected therefore scored 0.0 for *both* arms, which reports
// no winner while looking like a completed experiment.
func TestABTestScoringIsUnicodeAware(t *testing.T) {
	for _, tc := range []struct{ expected, reply string }{
		{"paris", "Naturally, PARIS."},
		{"москва", "Ответ: МОСКВА"},
		{"ähnlich", "Das ist ÄHNLICH."},
		{"café", "The CAFÉ on the corner."},
	} {
		t.Run(tc.expected, func(t *testing.T) {
			agent := &cannedAgent{reply: tc.reply}
			ab := newTest(agent, agent)

			results, err := ab.Run([]map[string]interface{}{
				{"input": "q", "expected": tc.expected},
			}, 0, false)
			if err != nil {
				t.Fatalf("Run: %v", err)
			}

			if mean := results["accuracy"].ControlVariant.Mean(); mean != 1.0 {
				t.Errorf("expected %q in reply %q scored %v, want 1.0",
					tc.expected, tc.reply, mean)
			}
		})
	}
}

// TestABTestScoringAgreesWithTestCaseValidate checks the two Go comparison paths do
// not drift. The A/B site now delegates to TestCase.Validate; this fails if it is ever
// open-coded again.
func TestABTestScoringAgreesWithTestCaseValidate(t *testing.T) {
	for _, tc := range []struct{ expected, reply string }{
		{"4", "The answer is 4."},
		{"Paris", "paris, of course"},
		{"москва", "Ответ: МОСКВА"},
		{"Jupiter", "Saturn"},
		{"", "anything at all"},
	} {
		agent := &cannedAgent{reply: tc.reply}
		ab := newTest(agent, agent)

		results, err := ab.Run([]map[string]interface{}{
			{"input": "q", "expected": tc.expected},
		}, 0, false)
		if err != nil {
			t.Fatalf("Run(%q): %v", tc.expected, err)
		}

		want := 0.0
		if (&TestCase{Expected: tc.expected}).Validate(tc.reply) {
			want = 1.0
		}

		if got := results["accuracy"].ControlVariant.Mean(); got != want {
			t.Errorf("ab score for expected=%q reply=%q = %v, TestCase.Validate says %v",
				tc.expected, tc.reply, got, want)
		}
	}
}

// TestABTestSurvivesAnErroringAgent is a regression test for a hard SIGSEGV. The
// results map called response.ContentString() unconditionally, outside the err == nil
// branch, so any agent whose Process failed crashed the process — the one case an A/B
// comparison most needs to survive, since a broken treatment arm is a normal outcome.
func TestABTestSurvivesAnErroringAgent(t *testing.T) {
	ab := newTest(&cannedAgent{reply: "4"}, &failingAgent{})

	results, err := ab.Run([]map[string]interface{}{
		{"input": "What is 2+2?", "expected": "4"},
	}, 0, false)
	if err != nil {
		t.Fatalf("Run: %v", err)
	}

	got := results["accuracy"]
	if got.ControlVariant.Mean() != 1.0 {
		t.Errorf("control mean = %v, want 1.0", got.ControlVariant.Mean())
	}
	if got.TreatmentVariant.Mean() != 0.0 {
		t.Errorf("erroring treatment mean = %v, want 0.0", got.TreatmentVariant.Mean())
	}
}

// TestABTestErroringAgentScoresZeroEvenWithNoExpected guards the err check on the
// accuracy branch specifically. With a non-empty Expected a failed Process is caught
// anyway, because actual is "" and Validate finds nothing — so dropping the err check
// would still look correct. With no Expected a successful answer is unmeasured
// (#827), so only this case distinguishes "did not answer" (a measured 0.0) from
// "nothing to check".
func TestABTestErroringAgentScoresZeroEvenWithNoExpected(t *testing.T) {
	ab := newTest(&cannedAgent{reply: "4"}, &failingAgent{})

	results, err := ab.Run([]map[string]interface{}{{"input": "q"}}, 0, false)
	if err != nil {
		t.Fatalf("Run: %v", err)
	}

	treatment := results["accuracy"].TreatmentVariant
	if treatment.SampleSize() != 1 || treatment.Unmeasured != 0 {
		t.Errorf("a failed Process gave %d samples, %d unmeasured; want 1 measured",
			treatment.SampleSize(), treatment.Unmeasured)
	}
	if mean := treatment.Mean(); mean != 0.0 {
		t.Errorf("a failed Process with no expected scored %v, want 0.0", mean)
	}
}

// TestABTestMissingExpectedIsUnmeasured pins #827 at the A/B site. An absent or nil
// Expected used to become "", which matches any reply, so the case scored 1.0 and an
// always-wrong arm's mean rose from 0.0 to 0.5 here. TypeScript scored the same case
// 0.0. Both now leave it out of the samples and count it.
func TestABTestMissingExpectedIsUnmeasured(t *testing.T) {
	ab := newTest(&cannedAgent{reply: "the answer is 7"}, &cannedAgent{reply: "the answer is 42"})

	results, err := ab.Run([]map[string]interface{}{
		{"input": "What is 6 x 7?", "expected": "42"},
		{"input": "What is 6 x 7?", "expected": "42"},
		{"input": "say anything"},
		{"input": "say anything", "expected": nil},
	}, 0, false)
	if err != nil {
		t.Fatalf("Run: %v", err)
	}

	got := results["accuracy"]
	for _, v := range []*ABVariant{got.ControlVariant, got.TreatmentVariant} {
		if v.SampleSize() != 2 || v.Unmeasured != 2 {
			t.Errorf("%s: %d samples, %d unmeasured; want 2 and 2", v.Name, v.SampleSize(), v.Unmeasured)
		}
	}
	if mean := got.ControlVariant.Mean(); mean != 0.0 {
		t.Errorf("always-wrong control mean = %v, want 0.0 over the measured cases", mean)
	}
	if mean := got.TreatmentVariant.Mean(); mean != 1.0 {
		t.Errorf("always-right treatment mean = %v, want 1.0", mean)
	}
}

// TestABTestLatencyIsMeasuredWithoutExpected checks only metrics that need Expected
// go unmeasured without it.
func TestABTestLatencyIsMeasuredWithoutExpected(t *testing.T) {
	agent := &cannedAgent{reply: "x"}
	ab := NewABTest("t", agent, agent, []string{"latency_ms"}, SignificanceLevel005, TestTypeTTest)

	results, err := ab.Run([]map[string]interface{}{{"input": "a"}, {"input": "b"}}, 0, false)
	if err != nil {
		t.Fatalf("Run: %v", err)
	}

	if v := results["latency_ms"].ControlVariant; v.SampleSize() != 2 || v.Unmeasured != 0 {
		t.Errorf("latency: %d samples, %d unmeasured; want 2 and 0", v.SampleSize(), v.Unmeasured)
	}
}

// TestABTestRecordsActualResponse checks the "actual" field still carries the
// response, since it is now read through a local rather than a second
// ContentString() call.
func TestABTestRecordsActualResponse(t *testing.T) {
	ab := newTest(&cannedAgent{reply: "The answer is 4."}, &failingAgent{})

	control, err := ab.evaluateVariant(context.Background(), ab.Control,
		[]map[string]interface{}{{"input": "q", "expected": "4"}})
	if err != nil {
		t.Fatalf("evaluateVariant: %v", err)
	}
	if got := control[0]["actual"]; got != "The answer is 4." {
		t.Errorf("actual = %q, want the agent's reply", got)
	}

	// A failed Process has no response to record; it must be empty, not a panic.
	treatment, err := ab.evaluateVariant(context.Background(), ab.Treatment,
		[]map[string]interface{}{{"input": "q", "expected": "4"}})
	if err != nil {
		t.Fatalf("evaluateVariant: %v", err)
	}
	if got := treatment[0]["actual"]; got != "" {
		t.Errorf("actual on error = %q, want empty", got)
	}
}

// TestTTestZeroVarianceSeparatesEqualFromDifferentMeans pins #835. When neither arm
// varies the standard error is 0, and tTest returned 1.0 ("no difference") whatever
// the means were, so an always-right arm against an always-wrong one, the most
// decisive result possible, read as inconclusive. Zero variance with equal means is
// genuinely no difference (1.0); with different means it is perfect separation, whose
// limiting p-value is 0.0. TypeScript's tTest already did this and is the reference.
func TestTTestZeroVarianceSeparatesEqualFromDifferentMeans(t *testing.T) {
	for _, tc := range []struct {
		name             string
		sample1, sample2 []float64
		wantP            float64
	}{
		{"equal means", []float64{1, 1, 1}, []float64{1, 1, 1, 1}, 1.0},
		{"equal means after rounding", []float64{0.1, 0.1, 0.1}, []float64{0.1, 0.1}, 1.0},
		{"different means", []float64{0, 0, 0}, []float64{1, 1, 1}, 0.0},
		{"different means, reversed", []float64{0.75, 0.75}, []float64{0.25, 0.25, 0.25}, 0.0},
	} {
		t.Run(tc.name, func(t *testing.T) {
			if got := tTest(tc.sample1, tc.sample2); got != tc.wantP {
				t.Errorf("tTest(%v, %v) = %v, want %v", tc.sample1, tc.sample2, got, tc.wantP)
			}
		})
	}
}

// TestTTestSingleSampleIsInconclusive guards the n < 2 check that the zero-variance
// rule depends on: one sample per arm has no variance estimate, so [0] against [1]
// must not be read as perfect separation.
func TestTTestSingleSampleIsInconclusive(t *testing.T) {
	if got := tTest([]float64{0}, []float64{1}); got != 1.0 {
		t.Errorf("tTest([0], [1]) = %v, want 1.0", got)
	}
}

// TestABTestAlwaysRightBeatsAlwaysWrongUnderTTest is #835's reproduction end to end:
// the default test type must name the winner Mann-Whitney already names.
func TestABTestAlwaysRightBeatsAlwaysWrongUnderTTest(t *testing.T) {
	cases := make([]map[string]interface{}, 20)
	for i := range cases {
		cases[i] = map[string]interface{}{"input": "What is 6 x 7?", "expected": "42"}
	}

	ab := newTest(&cannedAgent{reply: "the answer is 7"}, &cannedAgent{reply: "the answer is 42"})
	results, err := ab.Run(cases, 0, false)
	if err != nil {
		t.Fatalf("Run: %v", err)
	}

	got := results["accuracy"]
	if got.PValue != 0.0 {
		t.Errorf("p = %v, want 0.0 for perfect separation", got.PValue)
	}
	if got.Winner() != ab.Treatment.Name {
		t.Errorf("winner = %q, want %q", got.Winner(), ab.Treatment.Name)
	}
}
