using Xunit;
using static SpireLens.Core.CombatInputKind;

namespace SpireLens.Core.Tests;

/// <summary>Pins where undo and restart turn cut a fight's inputs.</summary>
public class CombatRewindPlanTests
{
    [Fact]
    public void Undo_NothingDone_HasNothingToTakeBack() =>
        Assert.Equal(-1, CombatRewindPlan.UndoKeepCount([]));

    [Fact]
    public void Undo_TakesBackOnlyTheLastAction() =>
        Assert.Equal(2, CombatRewindPlan.UndoKeepCount([PlayCard, UsePotion, PlayCard]));

    [Fact]
    public void Undo_TakesACardBackWithItsChoices() =>
        Assert.Equal(1, CombatRewindPlan.UndoKeepCount([PlayCard, PlayCard, Choice, Choice]));

    [Fact]
    public void Undo_AtTheStartOfATurn_GoesBackBeforeEndTurn() =>
        Assert.Equal(1, CombatRewindPlan.UndoKeepCount([PlayCard, EndTurn]));

    [Fact]
    public void Undo_ATurnStartChoice_KeepsTheTurnEnded() =>
        Assert.Equal(2, CombatRewindPlan.UndoKeepCount([PlayCard, EndTurn, Choice]));

    [Fact]
    public void Undo_AChoiceAtTheStartOfTheFight_ReturnsToThatChoice() =>
        Assert.Equal(0, CombatRewindPlan.UndoKeepCount([Choice]));

    [Fact]
    public void ActedThisTurn_IgnoresEarlierTurnsAndTurnStartChoices()
    {
        Assert.False(CombatRewindPlan.ActedThisTurn([]));
        Assert.False(CombatRewindPlan.ActedThisTurn([PlayCard, EndTurn]));
        Assert.False(CombatRewindPlan.ActedThisTurn([PlayCard, EndTurn, Choice]));
        Assert.True(CombatRewindPlan.ActedThisTurn([EndTurn, Choice, PlayCard, Choice]));
    }
}
