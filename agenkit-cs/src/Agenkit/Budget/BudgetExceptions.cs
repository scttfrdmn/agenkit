namespace Agenkit.Budget;

/// <summary>
/// Thrown by <see cref="BudgetLimiter"/> when the budget has been spent. Derives from
/// <see cref="InvalidOperationException"/>, which the limiter threw before this type existed.
/// </summary>
public class BudgetExceededException : InvalidOperationException
{
    /// <summary>Creates the exception for a budget and the amount spent against it.</summary>
    public BudgetExceededException(decimal budgetUsd, decimal spentUsd)
        : base($"budget of ${budgetUsd:F4} USD has been exhausted (spent: ${spentUsd:F4})")
    {
        BudgetUsd = budgetUsd;
        SpentUsd = spentUsd;
    }

    /// <summary>The budget, in USD.</summary>
    public decimal BudgetUsd { get; }

    /// <summary>The amount spent when the call was refused, in USD.</summary>
    public decimal SpentUsd { get; }
}

/// <summary>
/// Thrown by <see cref="BudgetLimiter"/> under <see cref="UnknownModelPolicy.Error"/> when a
/// response comes from a model with no known price. The call's usage has already been
/// recorded at the highest known rates (<see cref="ModelPricing.MaxRates"/>), so the budget
/// stays conservative. Price the model with <see cref="ModelPricing.SetRates"/> on
/// <see cref="CostTracker.Pricing"/> to clear the error.
/// </summary>
public class UnknownModelException : InvalidOperationException
{
    /// <summary>Creates the exception for an unpriced model ID.</summary>
    public UnknownModelException(string model)
        : base($"budget: no price for model '{model}'; set one with CostTracker.Pricing.SetRates " +
               "or choose another UnknownModelPolicy (its usage was recorded at the highest known rates)")
    {
        Model = model;
    }

    /// <summary>The model ID that has no price.</summary>
    public string Model { get; }
}
