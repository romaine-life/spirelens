using System.Collections.Generic;

namespace SpireLens.Core;

/// <summary>One player input of the fight in progress, as far as cutting the list is concerned.</summary>
public enum CombatInputKind
{
    PlayCard,
    UsePotion,
    DiscardPotion,
    EndTurn,

    /// <summary>A card selection the game asked for.</summary>
    Choice,
}

/// <summary>
/// Where to cut a fight's input list so that replaying what is left lands one
/// step earlier. No game types, so the rules can be tested on their own.
/// </summary>
public static class CombatRewindPlan
{
    /// <summary>
    /// How many inputs to keep to take back the last thing the player did, or
    /// -1 when there is nothing to take back.
    ///
    /// A choice asked for by a card or potion goes back with it. One asked for
    /// with no card or potion behind it (at the end or start of a turn, or at
    /// the start of the fight) is a step of its own, so it can be made again
    /// without giving the whole turn back.
    /// </summary>
    public static int UndoKeepCount(IReadOnlyList<CombatInputKind> inputs)
    {
        int last = inputs.Count - 1;
        if (last < 0) return -1;
        if (inputs[last] != CombatInputKind.Choice) return last;

        int owner = last;
        while (owner >= 0 && inputs[owner] == CombatInputKind.Choice) owner--;
        bool ownedByAction = owner >= 0 && inputs[owner] != CombatInputKind.EndTurn;
        return ownedByAction ? owner : last;
    }

    /// <summary>Whether the player has done anything since a turn was last ended.</summary>
    public static bool ActedThisTurn(IReadOnlyList<CombatInputKind> inputs)
    {
        for (int i = inputs.Count - 1; i >= 0 && inputs[i] != CombatInputKind.EndTurn; i--)
            if (inputs[i] != CombatInputKind.Choice) return true;
        return false;
    }
}
