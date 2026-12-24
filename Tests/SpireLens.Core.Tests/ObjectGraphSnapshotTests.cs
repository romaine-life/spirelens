using System;
using System.Collections.Generic;
using Xunit;

namespace SpireLens.Core.Tests;

/// <summary>Pins what undo relies on: contents go back, into the same objects.</summary>
public class ObjectGraphSnapshotTests
{
    private sealed class Node { public bool Alive = true; public int Hits; public void Hear() => Hits++; }

    private sealed class Card(string name)
    {
        public readonly string Name = name;
        public int Cost;
        public Node? Effect;
        public (int Amount, List<int> Rolls) Pair = (1, [1]);
    }

    private sealed class Fight
    {
        public readonly List<Card> Hand = [];
        public readonly Dictionary<Card, int> Played = new();
        public readonly HashSet<string> Seen = [];
        public System.Threading.Tasks.TaskCompletionSource Waiting = new();
        public Fight? Self;
        public event Action? Changed;
        public void Raise() => Changed?.Invoke();
    }

    private static readonly ObjectGraphSnapshot.Taker Taker = new(new ObjectGraphSnapshot.Policy(
        type => type == typeof(Node), _ => false, o => o is Node, o => ((Node)o).Alive));

    [Fact]
    public void Restore_PutsContentsBackIntoTheSameObjects()
    {
        var strike = new Card("Strike") { Cost = 1 };
        var fight = new Fight { Hand = { strike }, Played = { [strike] = 2 }, Seen = { "a" } };
        fight.Self = fight;
        var hand = fight.Hand;
        var snapshot = Taker.Take([fight]);

        strike.Cost = 0;
        strike.Pair.Rolls.Add(9);
        strike.Pair.Amount = 7;
        fight.Hand.Clear();
        for (int i = 0; i < 50; i++) { var c = new Card("New"); fight.Hand.Add(c); fight.Played[c] = i; fight.Seen.Add($"{i}"); }
        snapshot.Restore();

        Assert.Same(hand, fight.Hand);
        Assert.Same(strike, Assert.Single(fight.Hand));
        Assert.Equal(1, strike.Cost);
        Assert.Equal(1, strike.Pair.Amount);
        Assert.Equal([1], strike.Pair.Rolls);
        Assert.Equal(2, Assert.Single(fight.Played).Value);
        Assert.Equal(["a"], fight.Seen);
        fight.Played[new Card("After")] = 1;
        Assert.Equal(2, fight.Played.Count);
    }

    [Fact]
    public void Restore_KeepsWhateverIsWaitingNow()
    {
        var fight = new Fight();
        var snapshot = Taker.Take([fight]);
        var current = fight.Waiting = new();
        snapshot.Restore();
        Assert.Same(current, fight.Waiting);
    }

    [Fact]
    public void Restore_KeepsCurrentNodeSubscribers_AndRemembersTheRest()
    {
        var fight = new Fight();
        Node gone = new(), present = new();
        int model = 0, late = 0;
        fight.Changed += () => model++;
        fight.Changed += gone.Hear;
        var snapshot = Taker.Take([fight]);
        fight.Changed -= gone.Hear;
        fight.Changed += present.Hear;
        fight.Changed += () => late++;
        snapshot.Restore();
        fight.Raise();
        Assert.Equal((1, 0, 0, 1), (model, late, gone.Hits, present.Hits));
    }

    [Fact]
    public void Restore_DropsNodesThatNoLongerExist()
    {
        var card = new Card("Form") { Effect = new Node() };
        var snapshot = Taker.Take([card]);
        card.Effect.Alive = false;
        snapshot.Restore();
        Assert.Null(card.Effect);
    }
}
