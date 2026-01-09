//! RAPTOR Profile (Range RAPTOR) implementation.
//!
//! This module implements the RAPTOR Profile algorithm which computes
//! Pareto-optimal journeys for a range of departure times instead of
//! a single departure time.
//!
//! See `docs/raptor-profile.md` for algorithm details.

use std::cell::RefCell;

use s2::latlng::LatLng;
use tracing::{debug, trace};

use crate::timetable::{Route, RouteStop, Stop, Time, Timetable, Trip};

// ============================================================================
// Core Data Structures
// ============================================================================

/// A breakpoint in the arrival profile (step function).
///
/// Represents: "If you depart from the origin at `departure_time`,
/// you can arrive at this stop at `arrival_time`."
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileBreakpoint {
    /// The departure time from the origin (not from this stop).
    pub departure_time: Time,
    /// The arrival time at this stop.
    pub arrival_time: Time,
    /// Index into the step_log for journey reconstruction.
    pub journey_ref: usize,
}

impl ProfileBreakpoint {
    /// Creates a new breakpoint.
    pub fn new(departure_time: Time, arrival_time: Time, journey_ref: usize) -> Self {
        Self {
            departure_time,
            arrival_time,
            journey_ref,
        }
    }
}

/// A step function representing arrival times as a function of departure time.
///
/// For a given stop, this answers: "If I depart from the origin at time τ,
/// what is the earliest arrival time at this stop?"
///
/// The function is represented as a list of breakpoints sorted by
/// departure_time in **descending** order (latest first).
///
/// ```text
/// arrival_time
///      ^
/// 9:10 |          ┌──────────
///      |          │
/// 8:55 |     ┌────┘
///      |     │
/// 8:45 |─────┘
///      └────────────────────> departure_time
///          8:00  8:15  8:30
/// ```
#[derive(Debug, Clone, Default)]
pub struct ArrivalProfile {
    /// Breakpoints sorted by departure_time in DESCENDING order.
    breakpoints: Vec<ProfileBreakpoint>,
}

impl ArrivalProfile {
    /// Creates an empty profile.
    pub fn new() -> Self {
        Self {
            breakpoints: Vec::new(),
        }
    }

    /// Returns true if the profile has no breakpoints.
    pub fn is_empty(&self) -> bool {
        self.breakpoints.is_empty()
    }

    /// Returns the number of breakpoints.
    pub fn len(&self) -> usize {
        self.breakpoints.len()
    }

    /// Evaluates the function: for a departure at `dep_time`, what's the arrival time?
    ///
    /// Returns `None` if no journey is possible for this departure time.
    pub fn get_arrival(&self, dep_time: Time) -> Option<&ProfileBreakpoint> {
        // Breakpoints are sorted descending by departure_time.
        // Find the first breakpoint with departure_time <= dep_time.
        self.breakpoints
            .iter()
            .find(|bp| bp.departure_time.epoch_seconds() <= dep_time.epoch_seconds())
    }

    /// Checks if a breakpoint would be added without actually adding it.
    ///
    /// Returns `true` if the breakpoint is not dominated.
    #[inline]
    pub fn would_add(&self, new_bp: &ProfileBreakpoint) -> bool {
        // Check if new_bp is dominated by any existing breakpoint.
        !self.breakpoints.iter().any(|existing| {
            existing.departure_time.epoch_seconds() >= new_bp.departure_time.epoch_seconds()
                && existing.arrival_time.epoch_seconds() <= new_bp.arrival_time.epoch_seconds()
        })
    }

    /// Forces adding a breakpoint that is known not to be dominated.
    ///
    /// SAFETY: Caller must have called `would_add` first and it returned true.
    #[inline]
    pub fn force_add(&mut self, new_bp: ProfileBreakpoint) {
        // Remove any breakpoints dominated by the new one.
        self.breakpoints.retain(|existing| {
            !(new_bp.departure_time.epoch_seconds() >= existing.departure_time.epoch_seconds()
                && new_bp.arrival_time.epoch_seconds() <= existing.arrival_time.epoch_seconds())
        });

        // Insert while maintaining descending order by departure_time.
        let pos = self
            .breakpoints
            .iter()
            .position(|bp| bp.departure_time.epoch_seconds() < new_bp.departure_time.epoch_seconds())
            .unwrap_or(self.breakpoints.len());
        self.breakpoints.insert(pos, new_bp);
    }

    /// Attempts to add a breakpoint to the profile.
    ///
    /// A breakpoint is only added if it **improves** the function, i.e.,
    /// if it's not dominated by any existing breakpoint.
    ///
    /// Returns `true` if the breakpoint was added.
    pub fn try_add(&mut self, new_bp: ProfileBreakpoint) -> bool {
        if !self.would_add(&new_bp) {
            return false;
        }
        self.force_add(new_bp);
        true
    }

    /// Returns an iterator over all breakpoints (in descending departure_time order).
    pub fn iter(&self) -> impl Iterator<Item = &ProfileBreakpoint> {
        self.breakpoints.iter()
    }

    /// Merges another profile into this one.
    ///
    /// All non-dominated breakpoints from `other` are added.
    pub fn merge(&mut self, other: &ArrivalProfile) {
        for bp in &other.breakpoints {
            self.try_add(bp.clone());
        }
    }

    /// Returns all breakpoints as a slice.
    pub fn breakpoints(&self) -> &[ProfileBreakpoint] {
        &self.breakpoints
    }
}

// ============================================================================
// Internal Step for Journey Reconstruction
// ============================================================================

/// A step in the journey, used for reconstructing the full itinerary.
#[derive(Debug, Clone)]
pub struct ProfileInternalStep<'a> {
    /// Index of the previous step (0 = origin).
    pub previous_step: usize,
    /// The round number (0 = initial walk, 1+ = transit rounds).
    pub round: u32,
    /// The departure location/stop.
    pub from: ProfileStepLocation<'a>,
    /// The arrival location/stop.
    pub to: ProfileStepLocation<'a>,
    /// The route taken (None for walks/transfers).
    pub route: Option<Route>,
    /// The trip taken (None for walks/transfers).
    pub trip: Option<Trip>,
    /// Departure time from `from`.
    pub departure: Time,
    /// Arrival time at `to`.
    pub arrival: Time,
    /// Original departure time from the origin.
    pub origin_departure: Time,
}

/// Location in a profile step: either a stop or a coordinate.
#[derive(Debug, Clone, PartialEq)]
pub enum ProfileStepLocation<'a> {
    Stop(&'a Stop),
    Location(LatLng),
}

impl<'a> ProfileStepLocation<'a> {
    pub fn latlng(&self) -> LatLng {
        match self {
            ProfileStepLocation::Stop(stop) => stop.location(),
            ProfileStepLocation::Location(latlng) => *latlng,
        }
    }
}

// ============================================================================
// Router Context
// ============================================================================

/// Information about a marked route for profile scanning.
#[derive(Debug, Clone)]
struct MarkedRouteInfo {
    /// The earliest stop sequence where we can board.
    first_marked_stop_seq: usize,
}

/// Context for the RAPTOR Profile algorithm.
pub struct ProfileRouterContext<'a, T: Timetable<'a>> {
    /// Profiles per round and per stop: profiles[round][stop_id]
    profiles: Vec<Vec<ArrivalProfile>>,

    /// Stops marked in the current round.
    marked_stops: Vec<bool>,

    /// Routes that need to be scanned.
    marked_routes: RefCell<Vec<Option<MarkedRouteInfo>>>,

    /// Reference to the timetable.
    timetable: &'a T,

    /// Target stops with their walking costs (in seconds).
    targets: Vec<(usize, u32)>,

    /// Maximum number of transfers allowed.
    max_transfers: Option<usize>,

    /// Step log for journey reconstruction.
    step_log: Vec<ProfileInternalStep<'a>>,

    /// Time range for the query.
    time_range: (Time, Time),

    /// Origin stops with their walking costs from the start location.
    origin_stops: Vec<(usize, u32)>,
}

impl<'a, T: Timetable<'a>> ProfileRouterContext<'a, T> {
    /// Creates a new profile router context.
    pub fn new(
        timetable: &'a T,
        origin_stops: Vec<(usize, u32)>,
        targets: Vec<(usize, u32)>,
        max_transfers: Option<usize>,
        time_range: (Time, Time),
    ) -> Self {
        let stop_count = timetable.stop_count();
        let route_count = timetable.routes().len();

        // Initialize with round 0 (initial walk from origin)
        let mut profiles = Vec::new();
        profiles.push(vec![ArrivalProfile::new(); stop_count]);

        Self {
            profiles,
            marked_stops: vec![false; stop_count],
            marked_routes: RefCell::new(vec![None; route_count]),
            timetable,
            targets,
            max_transfers,
            step_log: vec![ProfileInternalStep {
                previous_step: 0,
                round: 0,
                from: ProfileStepLocation::Location(LatLng::from_degrees(0.0, 0.0)),
                to: ProfileStepLocation::Location(LatLng::from_degrees(0.0, 0.0)),
                route: None,
                trip: None,
                departure: Time::epoch(),
                arrival: Time::epoch(),
                origin_departure: Time::epoch(),
            }],
            time_range,
            origin_stops,
        }
    }

    /// Initializes the profiles for the origin stops.
    ///
    /// For Profile RAPTOR, we need to consider all possible departure times
    /// within the range. We do this by creating a breakpoint for each
    /// trip departure from the origin stops within the time range.
    pub fn init(&mut self, start_location: LatLng) {
        let (t_start, t_end) = self.time_range;

        // Collect all departure events from origin stops within the time range
        let mut departure_events: Vec<(usize, u32, Time)> = Vec::new(); // (stop_id, walk_cost, departure_time)

        for &(stop_id, walk_cost) in &self.origin_stops {
            let stop = self.timetable.stop(stop_id);

            // For each route serving this stop, get all trip departures in the range
            for stop_route in stop.stop_routes(self.timetable) {
                let route = self.timetable.route(stop_route.route_id());
                let stop_seq = stop_route.stop_seq();

                for trip in route.route_trips(self.timetable) {
                    let trip_stop_times = trip.stop_times(self.timetable);
                    let trip_dep = trip_stop_times[stop_seq].departure();

                    // The origin departure time is: trip_dep - walk_cost
                    // (we need to leave origin early enough to catch this trip)
                    let origin_dep = if trip_dep.epoch_seconds() > walk_cost {
                        Time::from_epoch_seconds(trip_dep.epoch_seconds() - walk_cost)
                    } else {
                        continue; // Can't catch this trip
                    };

                    // Only consider trips where we can depart within the time range
                    if origin_dep.epoch_seconds() >= t_start.epoch_seconds()
                        && origin_dep.epoch_seconds() <= t_end.epoch_seconds()
                    {
                        departure_events.push((stop_id, walk_cost, origin_dep));
                    }
                }
            }
        }

        // Sort departure events by origin departure time (descending - latest first)
        // This is crucial for the self-pruning property
        departure_events.sort_by(|a, b| b.2.epoch_seconds().cmp(&a.2.epoch_seconds()));

        // Remove duplicates (same stop, same departure time)
        departure_events.dedup_by(|a, b| a.0 == b.0 && a.2.epoch_seconds() == b.2.epoch_seconds());

        debug!(
            "Profile RAPTOR init: {} departure events from {} origin stops",
            departure_events.len(),
            self.origin_stops.len()
        );

        // Create breakpoints for each departure event
        for (stop_id, walk_cost, origin_dep) in departure_events {
            let stop = self.timetable.stop(stop_id);
            let arrival_at_stop = origin_dep.plus_seconds(walk_cost);

            // Create step log entry for the initial walk
            let step_idx = self.step_log.len();
            self.step_log.push(ProfileInternalStep {
                previous_step: 0,
                round: 0,
                from: ProfileStepLocation::Location(start_location),
                to: ProfileStepLocation::Stop(stop),
                route: None,
                trip: None,
                departure: origin_dep,
                arrival: arrival_at_stop,
                origin_departure: origin_dep,
            });

            let bp = ProfileBreakpoint::new(origin_dep, arrival_at_stop, step_idx);

            if self.profiles[0][stop_id].try_add(bp) {
                self.marked_stops[stop_id] = true;
            }
        }

        // Also add a breakpoint at t_start to ensure we explore from the beginning
        for &(stop_id, walk_cost) in &self.origin_stops {
            let stop = self.timetable.stop(stop_id);

            let step_idx = self.step_log.len();
            self.step_log.push(ProfileInternalStep {
                previous_step: 0,
                round: 0,
                from: ProfileStepLocation::Location(start_location),
                to: ProfileStepLocation::Stop(stop),
                route: None,
                trip: None,
                departure: t_start,
                arrival: t_start.plus_seconds(walk_cost),
                origin_departure: t_start,
            });

            let bp = ProfileBreakpoint::new(t_start, t_start.plus_seconds(walk_cost), step_idx);
            if self.profiles[0][stop_id].try_add(bp) {
                self.marked_stops[stop_id] = true;
            }
        }
    }

    /// Executes one round of the profile RAPTOR algorithm.
    ///
    /// Returns `true` if any improvements were made.
    pub fn do_round(&mut self, round: u32) -> bool {
        let mut any_improvements = false;

        // Ensure we have space for this round
        while self.profiles.len() <= round as usize {
            // Clone the previous round's profiles
            let prev = self.profiles.last().cloned().unwrap_or_else(|| {
                vec![ArrivalProfile::new(); self.timetable.stop_count()]
            });
            self.profiles.push(prev);
        }

        // Reset marked routes
        {
            let mut marked_routes = self.marked_routes.borrow_mut();
            for route_info in marked_routes.iter_mut() {
                *route_info = None;
            }
        }

        // Phase 1: Mark routes based on marked stops from previous round
        self.mark_routes_from_stops(round);

        // Phase 2: Scan marked routes
        any_improvements |= self.scan_routes(round);

        // Phase 3: Process transfers
        any_improvements |= self.process_transfers(round);

        // Clear marked stops for next round
        for marked in &mut self.marked_stops {
            *marked = false;
        }

        any_improvements
    }

    /// Marks routes that need to be scanned based on marked stops.
    fn mark_routes_from_stops(&mut self, round: u32) {
        let prev_round = (round - 1) as usize;
        let mut marked_routes = self.marked_routes.borrow_mut();

        let mut stops_with_breakpoints = 0;
        let mut total_breakpoints = 0;
        let mut routes_marked = 0;

        for stop_id in 0..self.timetable.stop_count() {
            // Check if this stop has any breakpoints from the previous round
            if self.profiles[prev_round][stop_id].is_empty() {
                continue;
            }

            stops_with_breakpoints += 1;
            total_breakpoints += self.profiles[prev_round][stop_id].len();
            let stop = self.timetable.stop(stop_id);

            // Mark all routes serving this stop
            for stop_route in stop.stop_routes(self.timetable) {
                let route_id = stop_route.route_id();
                let stop_seq = stop_route.stop_seq();

                if let Some(ref mut info) = marked_routes[route_id] {
                    // Update first_marked_stop_seq if this stop is earlier in the route
                    if stop_seq < info.first_marked_stop_seq {
                        info.first_marked_stop_seq = stop_seq;
                    }
                } else {
                    marked_routes[route_id] = Some(MarkedRouteInfo {
                        first_marked_stop_seq: stop_seq,
                    });
                    routes_marked += 1;
                }
            }
        }

        debug!(
            "Round {}: mark_routes_from_stops - {} stops with {} breakpoints, {} routes marked",
            round, stops_with_breakpoints, total_breakpoints, routes_marked
        );
    }

    /// Scans all marked routes and updates arrival profiles.
    fn scan_routes(&mut self, round: u32) -> bool {
        let mut any_improvements = false;
        let prev_round = (round - 1) as usize;

        // Collect route IDs to scan
        let route_ids: Vec<usize> = self
            .marked_routes
            .borrow()
            .iter()
            .enumerate()
            .filter_map(|(id, info)| info.as_ref().map(|_| id))
            .collect();

        let mut routes_scanned = 0;
        let mut trips_found = 0;
        let mut boarding_attempts = 0;

        for route_id in route_ids {
            let route = self.timetable.route(route_id);
            let route_stops = route.route_stops(self.timetable);
            let route_trips = route.route_trips(self.timetable);

            // Get first marked stop sequence
            let first_marked_seq = self
                .marked_routes
                .borrow()
                [route_id]
                .as_ref()
                .map(|info| info.first_marked_stop_seq)
                .unwrap_or(0);

            // Active trips: (origin_departure_time, trip, boarding_stop_seq, previous_step)
            let mut active_trips: Vec<(Time, Trip, usize, usize)> = Vec::new();
            routes_scanned += 1;

            // Scan the route from the first marked stop
            for (stop_seq, route_stop) in route_stops.iter().enumerate() {
                if stop_seq < first_marked_seq {
                    continue;
                }

                let stop_id = route_stop.id();

                // ALIGHT: For each active trip, compute arrival at this stop
                for (origin_dep, trip, boarding_seq, prev_step) in &active_trips {
                    let trip_stop_times = trip.stop_times(self.timetable);
                    let arrival_time = trip_stop_times[stop_seq].arrival();

                    // Check if this breakpoint would be added before creating step log entry
                    // This avoids wasting allocations for dominated breakpoints
                    let temp_bp = ProfileBreakpoint::new(*origin_dep, arrival_time, 0);
                    if self.profiles[round as usize][stop_id].would_add(&temp_bp) {
                        // Create step log entry only if the breakpoint will be added
                        let step_idx = self.step_log.len();
                        let boarding_stop = &route_stops[*boarding_seq];
                        self.step_log.push(ProfileInternalStep {
                            previous_step: *prev_step,
                            round,
                            from: ProfileStepLocation::Stop(boarding_stop.stop(self.timetable)),
                            to: ProfileStepLocation::Stop(route_stop.stop(self.timetable)),
                            route: Some(route.clone()),
                            trip: Some(trip.clone()),
                            departure: trip_stop_times[*boarding_seq].departure(),
                            arrival: arrival_time,
                            origin_departure: *origin_dep,
                        });

                        let bp = ProfileBreakpoint::new(*origin_dep, arrival_time, step_idx);
                        self.profiles[round as usize][stop_id].force_add(bp);
                        self.marked_stops[stop_id] = true;
                        any_improvements = true;
                        trace!(
                            "Round {}: Improved stop {} via route {}, dep={}, arr={}",
                            round,
                            stop_id,
                            route_id,
                            origin_dep.epoch_seconds(),
                            arrival_time.epoch_seconds()
                        );
                    }
                }

                // BOARD: For each breakpoint at this stop from previous round,
                // find the earliest trip we can board
                for bp in self.profiles[prev_round][stop_id].iter() {
                    boarding_attempts += 1;

                    // Find earliest trip departing after bp.arrival_time
                    if let Some(trip) = self.find_earliest_trip(route_trips, route_stop, &bp.arrival_time) {
                        trips_found += 1;
                        // Check if this improves any active trip for this origin departure
                        let dominated = active_trips.iter().any(|(dep, _, _, _)| {
                            dep.epoch_seconds() <= bp.departure_time.epoch_seconds()
                        });

                        if !dominated {
                            // Add or update active trip
                            active_trips.push((bp.departure_time, trip, stop_seq, bp.journey_ref));
                        }
                    }
                }
            }
        }

        debug!(
            "Round {}: scan_routes - {} routes scanned, {} boarding attempts, {} trips found, improvements={}",
            round, routes_scanned, boarding_attempts, trips_found, any_improvements
        );

        any_improvements
    }

    /// Finds the earliest trip on a route that departs from a stop at or after a given time.
    fn find_earliest_trip(
        &self,
        trips: &[Trip],
        route_stop: &RouteStop,
        not_before: &Time,
    ) -> Option<Trip> {
        let stop_seq = route_stop.stop_seq();

        // Binary search for the earliest trip departing at or after not_before
        let position = match trips.binary_search_by_key(not_before, |trip| {
            trip.stop_times(self.timetable)[stop_seq].departure()
        }) {
            Ok(pos) => pos,
            Err(pos) => pos,
        };

        if position < trips.len() {
            Some(trips[position].clone())
        } else {
            None
        }
    }

    /// Processes footpath transfers from marked stops.
    fn process_transfers(&mut self, round: u32) -> bool {
        let mut any_improvements = false;

        // Collect marked stops
        let marked_stop_ids: Vec<usize> = self
            .marked_stops
            .iter()
            .enumerate()
            .filter_map(|(id, &marked)| if marked { Some(id) } else { None })
            .collect();

        for stop_id in marked_stop_ids {
            let stop = self.timetable.stop(stop_id);

            // Get breakpoints at this stop from current round
            let breakpoints: Vec<ProfileBreakpoint> = self.profiles[round as usize][stop_id]
                .breakpoints()
                .to_vec();

            for transfer in self.timetable.transfers_from(stop_id) {
                let to_stop = transfer.to(self.timetable);
                let transfer_time = transfer.time_seconds();

                // Ensure profile for next round exists
                while self.profiles.len() <= (round + 1) as usize {
                    let prev = self.profiles.last().cloned().unwrap_or_else(|| {
                        vec![ArrivalProfile::new(); self.timetable.stop_count()]
                    });
                    self.profiles.push(prev);
                }

                for bp in &breakpoints {
                    let new_arrival = bp.arrival_time.plus_seconds(transfer_time);

                    // Check if this breakpoint would be added before creating step log entry
                    let temp_bp = ProfileBreakpoint::new(bp.departure_time, new_arrival, 0);
                    if self.profiles[(round + 1) as usize][to_stop.id()].would_add(&temp_bp) {
                        // Create step log entry only if the breakpoint will be added
                        let step_idx = self.step_log.len();
                        self.step_log.push(ProfileInternalStep {
                            previous_step: bp.journey_ref,
                            round,
                            from: ProfileStepLocation::Stop(stop),
                            to: ProfileStepLocation::Stop(to_stop),
                            route: None,
                            trip: None,
                            departure: bp.arrival_time,
                            arrival: new_arrival,
                            origin_departure: bp.departure_time,
                        });

                        let new_bp = ProfileBreakpoint::new(bp.departure_time, new_arrival, step_idx);
                        self.profiles[(round + 1) as usize][to_stop.id()].force_add(new_bp);
                        any_improvements = true;
                        trace!(
                            "Round {}: Transfer to stop {} improved, dep={}, arr={}",
                            round,
                            to_stop.id(),
                            bp.departure_time.epoch_seconds(),
                            new_arrival.epoch_seconds()
                        );
                    }
                }
            }
        }

        any_improvements
    }

    /// Runs the full profile RAPTOR algorithm.
    pub fn route_profile(&mut self, start_location: LatLng) {
        self.init(start_location);

        let max_rounds = self.max_transfers.map(|t| t + 1).unwrap_or(10);
        let mut round = 1u32;

        loop {
            if round > max_rounds as u32 {
                break;
            }

            debug!("Profile RAPTOR round {}", round);
            let improved = self.do_round(round);

            if !improved {
                debug!("No improvements in round {}, stopping", round);
                break;
            }

            round += 1;
        }

        debug!("Profile RAPTOR completed after {} rounds", round - 1);
    }

    /// Extracts the Pareto-optimal results at the target stops.
    ///
    /// Returns a list of (departure_time, arrival_time, num_transfers, journey_ref)
    /// for each Pareto-optimal journey.
    pub fn extract_results(&self) -> Vec<ProfileResult> {
        let mut results = ArrivalProfile::new();

        for (target_id, walk_cost) in &self.targets {
            for round in 0..self.profiles.len() {
                for bp in self.profiles[round][*target_id].iter() {
                    // Add walk cost to target
                    let final_arrival = bp.arrival_time.plus_seconds(*walk_cost);
                    let result_bp = ProfileBreakpoint::new(
                        bp.departure_time,
                        final_arrival,
                        bp.journey_ref,
                    );

                    // Create a ProfileResult with num_transfers
                    // For now, add to the profile and extract with round info later
                    results.try_add(result_bp);
                }
            }
        }

        // Convert to ProfileResult with proper transfer counts
        // For Profile RAPTOR results, we use 3-criteria Pareto dominance:
        // - Later departure is better (more flexibility for the traveler)
        // - Earlier arrival is better
        // - Fewer transfers is better
        // (d1, a1, t1) dominates (d2, a2, t2) if d1 >= d2 AND a1 <= a2 AND t1 <= t2
        // with at least one strict inequality
        let mut final_results: Vec<ProfileResult> = Vec::new();

        for (target_id, walk_cost) in &self.targets {
            for round in 0..self.profiles.len() {
                let num_transfers = if round == 0 { 0 } else { round - 1 };

                for bp in self.profiles[round][*target_id].iter() {
                    let final_arrival = bp.arrival_time.plus_seconds(*walk_cost);

                    // Check if this journey is dominated by any existing result
                    // Dominated means: existing has later-or-equal departure, earlier-or-equal arrival,
                    // and fewer-or-equal transfers (with at least one strict improvement)
                    let dominated = final_results.iter().any(|existing| {
                        existing.departure_time.epoch_seconds() >= bp.departure_time.epoch_seconds()
                            && existing.arrival_time.epoch_seconds() <= final_arrival.epoch_seconds()
                            && existing.num_transfers <= num_transfers
                            && (existing.departure_time.epoch_seconds() > bp.departure_time.epoch_seconds()
                                || existing.arrival_time.epoch_seconds() < final_arrival.epoch_seconds()
                                || existing.num_transfers < num_transfers)
                    });

                    if !dominated {
                        // Remove any results dominated by this new journey
                        final_results.retain(|existing| {
                            // existing is dominated if: bp has later-or-equal departure,
                            // earlier-or-equal arrival, fewer-or-equal transfers
                            // with at least one strict improvement
                            let dominated_by_new = bp.departure_time.epoch_seconds() >= existing.departure_time.epoch_seconds()
                                && final_arrival.epoch_seconds() <= existing.arrival_time.epoch_seconds()
                                && num_transfers <= existing.num_transfers
                                && (bp.departure_time.epoch_seconds() > existing.departure_time.epoch_seconds()
                                    || final_arrival.epoch_seconds() < existing.arrival_time.epoch_seconds()
                                    || num_transfers < existing.num_transfers);
                            !dominated_by_new
                        });

                        final_results.push(ProfileResult {
                            departure_time: bp.departure_time,
                            arrival_time: final_arrival,
                            num_transfers,
                            journey_ref: bp.journey_ref,
                            target_stop_id: *target_id,
                            walk_to_target: *walk_cost,
                        });
                    }
                }
            }
        }

        // Sort by departure time (descending) then arrival time (ascending)
        final_results.sort_by(|a, b| {
            match b.departure_time.epoch_seconds().cmp(&a.departure_time.epoch_seconds()) {
                std::cmp::Ordering::Equal => {
                    a.arrival_time.epoch_seconds().cmp(&b.arrival_time.epoch_seconds())
                }
                other => other,
            }
        });

        final_results
    }

    /// Returns a reference to the step log for journey reconstruction.
    pub fn step_log(&self) -> &[ProfileInternalStep<'a>] {
        &self.step_log
    }

    /// Returns a reference to the timetable.
    pub fn timetable(&self) -> &'a T {
        self.timetable
    }
}

/// A Pareto-optimal journey result from profile RAPTOR.
#[derive(Debug, Clone)]
pub struct ProfileResult {
    /// Departure time from the origin.
    pub departure_time: Time,
    /// Final arrival time at the destination (including walk).
    pub arrival_time: Time,
    /// Number of transfers (transit legs - 1).
    pub num_transfers: usize,
    /// Index into the step log for journey reconstruction.
    pub journey_ref: usize,
    /// The target stop ID where we arrived by transit.
    pub target_stop_id: usize,
    /// Walk time from target stop to final destination.
    pub walk_to_target: u32,
}

// ============================================================================
// Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_profile_breakpoint_dominance() {
        let mut profile = ArrivalProfile::new();

        // Add first breakpoint: depart at 100, arrive at 200
        let bp1 = ProfileBreakpoint::new(
            Time::from_epoch_seconds(100),
            Time::from_epoch_seconds(200),
            0,
        );
        assert!(profile.try_add(bp1));
        assert_eq!(profile.len(), 1);

        // Try to add dominated breakpoint: depart at 90, arrive at 210 (dominated by bp1)
        let bp2 = ProfileBreakpoint::new(
            Time::from_epoch_seconds(90),
            Time::from_epoch_seconds(210),
            1,
        );
        assert!(!profile.try_add(bp2));
        assert_eq!(profile.len(), 1);

        // Add non-dominated breakpoint: depart at 80, arrive at 180 (earlier arrival)
        let bp3 = ProfileBreakpoint::new(
            Time::from_epoch_seconds(80),
            Time::from_epoch_seconds(180),
            2,
        );
        assert!(profile.try_add(bp3));
        assert_eq!(profile.len(), 2);

        // This new breakpoint dominates bp1
        let bp4 = ProfileBreakpoint::new(
            Time::from_epoch_seconds(100),
            Time::from_epoch_seconds(190),
            3,
        );
        assert!(profile.try_add(bp4));
        // bp1 should be removed, bp3 and bp4 remain
        assert_eq!(profile.len(), 2);
    }

    #[test]
    fn test_profile_evaluation() {
        let mut profile = ArrivalProfile::new();

        // Add breakpoints (will be sorted descending by departure time)
        profile.try_add(ProfileBreakpoint::new(
            Time::from_epoch_seconds(100),
            Time::from_epoch_seconds(150),
            0,
        ));
        profile.try_add(ProfileBreakpoint::new(
            Time::from_epoch_seconds(50),
            Time::from_epoch_seconds(120),
            1,
        ));

        // Query for departure at 80 -> should get bp with dep=50
        let result = profile.get_arrival(Time::from_epoch_seconds(80));
        assert!(result.is_some());
        assert_eq!(result.unwrap().departure_time.epoch_seconds(), 50);

        // Query for departure at 100 -> should get bp with dep=100
        let result = profile.get_arrival(Time::from_epoch_seconds(100));
        assert!(result.is_some());
        assert_eq!(result.unwrap().departure_time.epoch_seconds(), 100);

        // Query for departure at 40 -> no result (too early)
        let result = profile.get_arrival(Time::from_epoch_seconds(40));
        assert!(result.is_none());
    }

    #[test]
    fn test_profile_merge() {
        let mut profile1 = ArrivalProfile::new();
        profile1.try_add(ProfileBreakpoint::new(
            Time::from_epoch_seconds(100),
            Time::from_epoch_seconds(200),
            0,
        ));

        let mut profile2 = ArrivalProfile::new();
        profile2.try_add(ProfileBreakpoint::new(
            Time::from_epoch_seconds(80),
            Time::from_epoch_seconds(180),
            1,
        ));

        profile1.merge(&profile2);

        assert_eq!(profile1.len(), 2);
    }
}
