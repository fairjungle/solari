# RAPTOR Profile Algorithm (rRAPTOR / Range RAPTOR)

## Overview

RAPTOR Profile is an extension of the RAPTOR algorithm that computes optimal journeys for a **range of departure times** instead of a single departure time. While standard RAPTOR answers "What is the best journey if I leave at exactly 8:00?", RAPTOR Profile answers "What are all the best journeys if I leave anytime between 8:00 and 10:00?".

## Key Concepts

### Standard RAPTOR vs RAPTOR Profile

| Aspect | Standard RAPTOR | RAPTOR Profile |
|--------|-----------------|----------------|
| Input | Single departure time τ | Time interval [T_start, T_end] |
| Output | One arrival time per round k | Step function f(τ) → arrival for each (k, stop) |
| State per stop | `τ_k(p)` = single time value | `profile_k(p)` = complete function |
| Pruning | Local + target | Target only |

### Step Functions (Arrival Profiles)

For each stop and each round k, we maintain a **step function** (also called arrival profile):

```
profile[k][stop] = f(τ_dep) → arrival_time
```

This function answers: "If I depart from the origin at time τ_dep, what is the earliest arrival time at this stop using at most k-1 transfers?"

#### Visual Representation

```
Stop X, round 1 (direct connection):

arrival_time
     ^
9:10 |          ┌──────────────────
     |          │
8:55 |     ┌────┘
     |     │
8:45 |─────┘
     |
     └────────────────────────────> departure_time
         8:00  8:15  8:30  9:00

Interpretation:
- Depart at [8:00, 8:15) → Arrive at 8:45
- Depart at [8:15, 8:30) → Arrive at 8:55
- Depart at [8:30, 9:00) → Arrive at 9:10
```

The step function is stored as a sorted list of **breakpoints** `(departure_time, arrival_time)`.

### Self-Pruning Property

RAPTOR Profile exploits a key observation: when processing departures from **latest to earliest**, we can automatically prune dominated journeys.

**Mechanism:**
1. Process trips/departures in **descending** order of departure time
2. Do **not reset** profiles between iterations
3. A new breakpoint is only added if it **improves** the existing function

**Why it works:** If a later departure D1 arrives at time A1, then an earlier departure D2 can only be useful if it arrives earlier than A1 (since D2 < D1 is already worse on the departure criterion).

## Algorithm

### Data Structures

```rust
/// A breakpoint in the step function
struct ProfileBreakpoint {
    departure_time: Time,  // Earliest departure from origin for this breakpoint
    arrival_time: Time,    // Corresponding arrival time at this stop
    journey_ref: usize,    // Reference for journey reconstruction
}

/// Step function: arrival = f(departure) for a stop
struct ArrivalProfile {
    /// Breakpoints sorted by departure_time in DESCENDING order
    breakpoints: Vec<ProfileBreakpoint>,
}

/// Router state for profile queries
struct ProfileRouterContext {
    /// profiles[round][stop_id] = arrival profile
    profiles: Vec<Vec<ArrivalProfile>>,
    marked_stops: Vec<bool>,
    // ... other fields
}
```

### Dominance for Breakpoints

A breakpoint `(d1, a1)` **dominates** `(d2, a2)` if:
- `d1 <= d2` (earlier or same departure) AND
- `a1 <= a2` (earlier or same arrival)

When adding a new breakpoint:
1. If dominated by any existing breakpoint → reject
2. Otherwise, add and remove any breakpoints dominated by the new one

### Pseudocode

```
RAPTOR_PROFILE(source, target, [T_start, T_end]):

    // Initialization
    profiles[0..K][0..num_stops] = empty ArrivalProfile

    // Round 0: Walk from origin to nearby stops
    for each (origin_stop, walk_time) in nearby_stops(source):
        // For any departure τ in [T_start, T_end], arrival = τ + walk_time
        // This creates a "sliding" profile
        profiles[0][origin_stop].add_breakpoint(T_start, T_start + walk_time)
        mark(origin_stop)

    // RAPTOR rounds
    for round = 1 to max_rounds:

        // Copy profiles from previous round (we may only improve)
        for each stop:
            profiles[round][stop] = profiles[round-1][stop].clone()

        // === Phase 1: Route Scanning ===
        mark_routes_from_marked_stops()

        for each marked_route r:
            // "active_trips" maps departure_time → trip currently being ridden
            active_trips = Map<Time, Trip>

            for each stop_i on route r (in sequence):

                // ALIGHT: Update profile at stop_i from active trips
                for each (dep_time, trip) in active_trips:
                    arrival = trip.arrival_at(stop_i)
                    bp = Breakpoint(dep_time, arrival)
                    if profiles[round][stop_i].try_add(bp):
                        mark(stop_i)

                // BOARD: For each breakpoint at stop_i, find earliest trip
                for each bp in profiles[round-1][stop_i]:
                    if bp.arrival_time <= T_end:  // Can still board within range
                        earliest_trip = find_earliest_trip(r, stop_i, bp.arrival_time)
                        if earliest_trip exists:
                            // Update active_trips if this is better
                            update_active_trips(bp.departure_time, earliest_trip)

        // === Phase 2: Transfers (Footpaths) ===
        for each marked_stop p:
            for each transfer (p → q, duration):
                for each bp in profiles[round][p]:
                    new_arrival = bp.arrival_time + duration
                    new_bp = Breakpoint(bp.departure_time, new_arrival)
                    if profiles[round][q].try_add(new_bp):
                        mark(q)

        clear_marks()

        if no_improvements:
            break

    // Extract Pareto-optimal results at targets
    return merge_target_profiles(targets)
```

### Route Scanning Details

The route scanning phase is more complex in Profile RAPTOR because we track **multiple active trips** simultaneously (one for each departure time breakpoint).

```
For route r with stops [s0, s1, s2, ..., sn]:

active_trips: Map<departure_from_origin, (trip, boarding_stop)>

At each stop si:
  1. ALIGHT: For each active trip, compute arrival at si
     - Create breakpoint (departure_from_origin, arrival_at_si)
     - Try to add to profiles[round][si]

  2. BOARD: For each breakpoint in profiles[round-1][si]:
     - Find earliest trip departing after bp.arrival_time
     - If this trip is "better" than current active trip for bp.departure_time:
       - Update active_trips[bp.departure_time] = (new_trip, si)
```

**Optimization:** Instead of maintaining all active trips, we can observe that:
- Trips on the same route are ordered by departure time
- A later trip at the same stop will have a later arrival at all subsequent stops
- So we only need to track the "frontier" of active trips

## Pareto-Optimal Results

The final result is a set of **Pareto-optimal journeys** where no journey dominates another.

A journey J1 dominates J2 if:
- J1.departure_time >= J2.departure_time (later or same) AND
- J1.arrival_time <= J2.arrival_time (earlier or same) AND
- J1.num_transfers <= J2.num_transfers (fewer or same) AND
- At least one criterion is strictly better

### Per-Round Profiles

By maintaining separate profiles per round, we can distinguish:
- Round 1: Direct connections (0 transfers)
- Round 2: 1 transfer
- Round k: k-1 transfers

This allows users to choose between a faster journey with more transfers vs a slower direct connection.

## Complexity

- **Time:** O(K × |Routes| × |Stops per route| × B) where B is the average number of breakpoints per profile
- **Space:** O(K × |Stops| × B) for storing all profiles

In practice, B is bounded because:
1. Dominated breakpoints are pruned
2. Each trip on a route contributes at most one breakpoint
3. The number of useful breakpoints is limited by the number of distinct trips in the time range

## Implementation Notes

### Efficient Profile Operations

1. **Binary search** for `get_arrival(dep_time)`: Since breakpoints are sorted, use binary search
2. **Lazy evaluation**: Don't compute all breakpoints upfront; add them as discovered
3. **Memory pooling**: Reuse `ArrivalProfile` vectors between queries

### Comparison with Standard RAPTOR

For verification, RAPTOR Profile should give the same result as standard RAPTOR when:
- Query: Profile with interval [T, T] (single time)
- Expected: Same arrival time as RAPTOR(T)

### Journey Reconstruction

Each breakpoint stores a `journey_ref` that points to the step log, allowing full journey reconstruction:

```rust
struct ProfileInternalStep {
    previous_step: usize,
    round: u32,
    from_stop: StopId,
    to_stop: StopId,
    trip: Option<TripId>,  // None for walks/transfers
    departure: Time,
    arrival: Time,
}
```

To reconstruct a journey from a target breakpoint:
1. Follow `journey_ref` to get the last step
2. Follow `previous_step` chain back to origin
3. Convert to user-facing itinerary format

## References

1. Delling, D., Pajor, T., & Werneck, R. F. (2012). **Round-Based Public Transit Routing**. In ALENEX.
   - Original RAPTOR paper introducing the algorithm
   - https://www.microsoft.com/en-us/research/publication/round-based-public-transit-routing/

2. Delling, D., Pajor, T., & Werneck, R. F. (2015). **Round-Based Public Transit Routing**. Transportation Science, 49(3).
   - Extended journal version with rRAPTOR (Range RAPTOR) details
   - https://pubsonline.informs.org/doi/10.1287/trsc.2014.0534

3. Witt, S. (2015). **Trip-Based Public Transit Routing**. In ESA.
   - Alternative approach with similar profile concepts
