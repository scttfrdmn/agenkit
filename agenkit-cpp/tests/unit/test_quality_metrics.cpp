/**
 * @file test_quality_metrics.cpp
 * @brief Unit tests for AccuracyMetric and PrecisionRecallMetric's handling of
 *        cases with nothing to measure against (#827)
 */

#include <gtest/gtest.h>
#include "agenkit/evaluation/quality_metrics.hpp"
#include "agenkit/adapters/echo_agent.hpp"

#include <cmath>
#include <limits>
#include <memory>
#include <vector>

using namespace agenkit::evaluation;
using namespace agenkit::core;
using namespace agenkit::adapters;

namespace {

std::shared_ptr<Agent> any_agent() {
    return std::make_shared<EchoAgent>();
}

const Message kInput("user", "What is 6 x 7?");
const Message kOutput("assistant", "The answer is 42.");

}  // namespace

// An AccuracyMetric wired up without ctx["expected"] used to score 1.0 — a perfect
// run for a benchmark that never measured anything. It is now NaN: not a score.
TEST(AccuracyMetricTest, MissingExpectedIsUnmeasuredNotCorrect) {
    AccuracyMetric metric;

    EXPECT_TRUE(std::isnan(metric.measure(any_agent(), kInput, kOutput, nlohmann::json::object())));

    nlohmann::json null_expected = nlohmann::json::object();
    null_expected["expected"] = nullptr;
    EXPECT_TRUE(std::isnan(metric.measure(any_agent(), kInput, kOutput, null_expected)));

    // A present expected is still measured either way.
    nlohmann::json hit = nlohmann::json::object();
    hit["expected"] = "42";
    EXPECT_EQ(metric.measure(any_agent(), kInput, kOutput, hit), 1.0);

    nlohmann::json miss = nlohmann::json::object();
    miss["expected"] = "7";
    EXPECT_EQ(metric.measure(any_agent(), kInput, kOutput, miss), 0.0);
}

// Five cases, two of them unmeasured: accuracy is over the three that were measured,
// and the two are reported rather than folded in as passes.
TEST(AccuracyMetricTest, AggregateExcludesAndCountsUnmeasured) {
    AccuracyMetric metric;
    const double nan = std::numeric_limits<double>::quiet_NaN();

    auto stats = metric.aggregate({1.0, nan, 0.0, nan, 1.0});

    EXPECT_DOUBLE_EQ(stats["accuracy"].get<double>(), 2.0 / 3.0);
    EXPECT_DOUBLE_EQ(stats["total"].get<double>(), 3.0);
    EXPECT_DOUBLE_EQ(stats["correct"].get<double>(), 2.0);
    EXPECT_DOUBLE_EQ(stats["incorrect"].get<double>(), 1.0);
    EXPECT_DOUBLE_EQ(stats["unmeasured"].get<double>(), 2.0);
}

TEST(AccuracyMetricTest, AggregateWithNothingMeasured) {
    AccuracyMetric metric;
    const double nan = std::numeric_limits<double>::quiet_NaN();

    auto stats = metric.aggregate({nan, nan});

    EXPECT_DOUBLE_EQ(stats["accuracy"].get<double>(), 0.0);
    EXPECT_DOUBLE_EQ(stats["total"].get<double>(), 0.0);
    EXPECT_DOUBLE_EQ(stats["unmeasured"].get<double>(), 2.0);

    auto empty = metric.aggregate({});
    EXPECT_DOUBLE_EQ(empty["unmeasured"].get<double>(), 0.0);
}

// End to end: the score measure() hands back for a missing expected must be one that
// aggregate() excludes.
TEST(AccuracyMetricTest, MeasureAndAggregateAgreeOnUnmeasured) {
    AccuracyMetric metric;
    nlohmann::json hit = nlohmann::json::object();
    hit["expected"] = "42";

    std::vector<double> scores{
        metric.measure(any_agent(), kInput, kOutput, hit),
        metric.measure(any_agent(), kInput, kOutput, nlohmann::json::object()),
    };
    auto stats = metric.aggregate(scores);

    EXPECT_DOUBLE_EQ(stats["accuracy"].get<double>(), 1.0);
    EXPECT_DOUBLE_EQ(stats["total"].get<double>(), 1.0);
    EXPECT_DOUBLE_EQ(stats["unmeasured"].get<double>(), 1.0);
}

// Missing labels never touched the confusion matrix, but measure() returned 1.0 and
// nothing reported that the case was skipped.
TEST(PrecisionRecallMetricTest, MissingLabelsAreCountedAsUnmeasured) {
    PrecisionRecallMetric metric;

    nlohmann::json tp = nlohmann::json::object();
    tp["true_label"] = true;
    tp["predicted_label"] = true;
    EXPECT_EQ(metric.measure(any_agent(), kInput, kOutput, tp), 1.0);

    nlohmann::json only_truth = nlohmann::json::object();
    only_truth["true_label"] = true;
    EXPECT_TRUE(std::isnan(metric.measure(any_agent(), kInput, kOutput, only_truth)));
    EXPECT_TRUE(std::isnan(metric.measure(any_agent(), kInput, kOutput, nlohmann::json::object())));

    auto stats = metric.aggregate({});
    EXPECT_EQ(stats["true_positives"].get<int>(), 1);
    EXPECT_EQ(stats["unmeasured"].get<int>(), 2);
    EXPECT_DOUBLE_EQ(stats["precision"].get<double>(), 1.0);

    metric.reset();
    EXPECT_EQ(metric.aggregate({})["unmeasured"].get<int>(), 0);
}
