use std::{
    cell::RefCell,
    cmp::Ordering,
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::Arc,
    time::Instant,
};

use geo::ClosestPoint;
use geo_types::{Coord, Line, LineString, Point};
use s2::latlng::LatLng;
use serde::Serialize;
use solari_geomath::EARTH_RADIUS_APPROX;
use solari_spatial::SphereIndexMmap;
use solari_transfers::{fast_paths::FastGraphStatic, TransferGraph, TransferGraphSearcher};
use time::OffsetDateTime;
use tracing::{error, info, trace};

use crate::{
    api::{
        response::{ItineraryStats, RangeIterationStats, RangeRaptorStats, ResponseStatus, RoundStats, RoundTimings, SearchStats, SolariProfileResponse, SolariResponse},
        SolariItinerary, SolariLeg,
    },
    route_profile::{ProfileResult, ProfileRouterContext, ProfileStepLocation},
    spatial::FAKE_WALK_SPEED_SECONDS_PER_METER,
    timetable::TripStopTime,
};

use crate::timetable::{Route, RouteStop, Stop, Time, Timetable, Trip};

/// Toggle to switch between old (buggy) and new (fixed) transfer marking behavior.
/// When false: uses the old behavior (round + 1) which loses transfers.
/// When true: uses the new fix (round) which correctly explores transfers.
const USE_TRANSFER_FIX: bool = true;

pub struct Router<'a, T: Timetable<'a>> {
    timetable: T,
    transfer_graph: Option<Arc<TransferGraph<FastGraphStatic<'a>, SphereIndexMmap<'a, usize>>>>,
}

impl<'a, T: Timetable<'a>> Router<'a, T> {
    pub fn new(
        timetable: T,
        transfer_graph_path: Option<PathBuf>,
    ) -> Result<Router<'a, T>, anyhow::Error> {
        let transfer_graph = if let Some(path) = transfer_graph_path {
            info!("Opening transfer graph metadata db.");
            let database = Arc::new(redb::Database::open(path.join("graph_metadata.db"))?);
            info!("Opening transfer graph.");
            Some(Arc::new(
                TransferGraph::<FastGraphStatic, SphereIndexMmap<usize>>::read_from_dir(
                    path.clone(),
                    database,
                )?,
            ))
        } else {
            info!("No transfer graph path provided, using distance-based transfers");
            None
        };
        info!("Built router");
        Ok(Router {
            timetable,
            transfer_graph,
        })
    }

    /// Minimum number of stops to find for departure/arrival search.
    /// If fewer stops are found within the effective radius, the search continues.
    const MIN_STOPS_REQUIRED: usize = 5;

    /// Minimum search radius in meters (15km).
    /// The search will never use a smaller radius than this.
    const MIN_DISTANCE: f64 = 15000.0;

    pub fn nearest_stops(
        &'a self,
        location: LatLng,
        max_stops: Option<usize>,
        max_distance: Option<f64>,
        allow_transfer_only: bool,
    ) -> Vec<&'a Stop> {
        let mut stops: Vec<&'a Stop> = vec![];
        assert!(max_stops.is_some() || max_distance.is_some());
        let mut valid_count = 0;
        // Query more candidates than needed since we may filter out transfer-only stops.
        // In dense urban areas with metro/bus (transfer-only), we may need to skip
        // thousands of stops before finding mainline train stations.
        let query_limit = if allow_transfer_only { 1000 } else { 10000 };
        let candidates = self
            .timetable
            .nearest_stops(location.lat.deg(), location.lng.deg(), query_limit);

        // Effective max distance: at least MIN_DISTANCE (15km), or user's max_distance if larger
        let effective_max_distance = max_distance
            .map(|d| d.max(Self::MIN_DISTANCE))
            .unwrap_or(Self::MIN_DISTANCE);

        for (stop, dist) in candidates.iter() {
            let actual_stop = self.timetable.stop(stop.id());

            // Skip transfer-only stops unless explicitly allowed
            if !allow_transfer_only && actual_stop.is_transfer_only() {
                continue;
            }

            if let Some(max_stops) = max_stops {
                if valid_count >= max_stops {
                    break;
                }
            }
            if *dist > effective_max_distance {
                // Beyond effective max: only continue if we need more stops
                if valid_count >= Self::MIN_STOPS_REQUIRED {
                    break;
                }
            }
            stops.push(actual_stop);
            valid_count += 1;
        }
        stops
    }

    pub async fn route(
        &'a self,
        route_start_time: Time,
        start_location: LatLng,
        target_location: LatLng,
        max_distance_meters: Option<f64>,
        max_candidate_stops_each_side: Option<usize>,
        max_steps: Option<usize>,
        num_itineraries: Option<usize>,
        use_valhalla: bool,
        include_intermediate_stops: bool,
        search_until_end_of_day: bool,
        allow_transfer_only_endpoints: bool,
    ) -> SolariResponse {
        let start_stops = self.nearest_stops(
            start_location,
            max_candidate_stops_each_side,
            max_distance_meters,
            allow_transfer_only_endpoints,
        );

        let target_stops = self.nearest_stops(
            target_location,
            max_candidate_stops_each_side,
            max_distance_meters,
            allow_transfer_only_endpoints,
        );

        let target_costs: Vec<(usize, u32)> = target_stops
            .iter()
            .map(|stop| {
                (
                    stop.id(),
                    (FAKE_WALK_SPEED_SECONDS_PER_METER
                        * stop.location().distance(&target_location).rad()
                        * EARTH_RADIUS_APPROX) as u32,
                )
            })
            .collect();

        let overall_start = Instant::now();
        let min_itineraries = num_itineraries.unwrap_or(1);
        let mut all_itineraries: Vec<SolariItinerary> = Vec::new();
        let mut itinerary_stats: Vec<ItineraryStats> = Vec::new();
        let mut current_start_time = route_start_time;

        // Calculate end of day (midnight Paris time) cutoff for search_until_end_of_day mode
        // Paris is UTC+1 in winter, UTC+2 in summer
        // We approximate by using UTC+1 (3600 seconds offset) which means midnight Paris = 23:00 UTC
        let end_of_day_cutoff = if search_until_end_of_day {
            let start_epoch = route_start_time.epoch_seconds();
            // Adjust to Paris time (UTC+1 as approximation)
            let paris_offset: u32 = 3600; // 1 hour in seconds
            let paris_epoch = start_epoch + paris_offset;
            // Round down to start of day in Paris time
            let seconds_into_day = paris_epoch % 86400;
            let start_of_paris_day = paris_epoch - seconds_into_day;
            // End of Paris day, converted back to UTC
            let end_of_paris_day_utc = start_of_paris_day + 86400 - paris_offset;
            Some(Time::from_epoch_seconds(end_of_paris_day_utc))
        } else {
            None
        };

        // Run multiple RAPTOR searches to find different departure times
        let mut iteration = 0;
        loop {
            // Check termination conditions
            let should_continue = if search_until_end_of_day {
                // Continue if:
                // 1. We're still before end of day (keep finding all trips until midnight), OR
                // 2. We haven't hit the minimum number of results yet (guarantee at least N results)
                let before_end_of_day = end_of_day_cutoff
                    .map(|cutoff| current_start_time.epoch_seconds() < cutoff.epoch_seconds())
                    .unwrap_or(false);
                let below_minimum = all_itineraries.len() < min_itineraries;

                before_end_of_day || below_minimum
            } else {
                // Standard mode: just check iteration count
                iteration < min_itineraries
            };

            if !should_continue {
                break;
            }

            let mut context = RouterContext {
                best_times_per_round: Vec::new(),
                marked_stops: Vec::new(),
                marked_routes: Vec::new(),
                marked_route_ids: Vec::new(),
                marked_stop_ids: Vec::new(),
                timetable: &self.timetable,
                targets: target_costs.clone(),
                max_steps,
                max_step_delta: Some(2), // Allow some extra rounds for transfer options
                step_log: vec![InternalStep {
                    previous_step: 0usize,
                    from: InternalStepLocation::Location(LatLng::from_degrees(0.0, 0.0)),
                    to: InternalStepLocation::Location(LatLng::from_degrees(0.0, 0.0)),
                    route: None,
                    round: 0,
                    departure: Time::epoch(),
                    arrival: Time::epoch(),
                    trip: None,
                }],
                best_target_arrival: None,
                warm_best_times: None,
                current_query_departure: current_start_time,
                previous_trip_departures: std::collections::HashMap::new(),
            };
            // Skip walk cost after first iteration - we assume user is already at a station
            let skip_walk_cost = iteration > 0;
            context
                .init(current_start_time, start_location, &start_stops, skip_walk_cost)
                .await;

            let raptor_start = Instant::now();
            let round_stats = context.route().await;
            let raptor_duration = raptor_start.elapsed();

            let best = self.pick_best_itineraries(&context, &target_costs);
            if best.is_empty() {
                break;
            }

            let unwind_start = Instant::now();
            let itinerary = self.unwind_itinerary(
                &context,
                &best[0],
                current_start_time,
                &target_costs,
                start_location,
                target_location,
                use_valhalla,
                include_intermediate_stops,
            );
            let unwind_duration = unwind_start.elapsed();

            let raptor_us = raptor_duration.as_micros() as u64;
            let unwind_us = unwind_duration.as_micros() as u64;

            // Only include round stats for the first itinerary
            let rounds_for_stats = if iteration == 0 {
                Some(round_stats)
            } else {
                None
            };

            itinerary_stats.push(ItineraryStats {
                index: iteration,
                rounds: rounds_for_stats,
                raptor_duration_us: raptor_us,
                unwind_duration_us: unwind_us,
                total_duration_us: raptor_us + unwind_us,
            });

            // Find the departure time of the first transit leg to offset next search
            let first_transit_departure = itinerary.legs.iter().find_map(|leg| {
                if let SolariLeg::Transit { start_time, .. } = leg {
                    Some(start_time.clone())
                } else {
                    None
                }
            });

            if let Some(dep_time) = first_transit_departure {
                let dep_epoch = dep_time.0.unix_timestamp() as u32;

                // Check if this is a duplicate (same departure time as previous)
                let is_duplicate = all_itineraries.iter().any(|existing| {
                    existing.legs.iter().any(|leg| {
                        if let SolariLeg::Transit { start_time, .. } = leg {
                            *start_time == dep_time
                        } else {
                            false
                        }
                    })
                });

                if !is_duplicate {
                    all_itineraries.push(itinerary);
                    // Start next search 1 second after this departure
                    current_start_time = Time::from_epoch_seconds(dep_epoch + 1);
                } else {
                    break;
                }
            } else {
                // No transit leg found, can't continue
                all_itineraries.push(itinerary);
                break;
            }

            iteration += 1;
        }

        let overall_duration = overall_start.elapsed();

        SolariResponse {
            status: ResponseStatus::Ok,
            itineraries: all_itineraries,
            stats: Some(SearchStats {
                itineraries: itinerary_stats,
                total_duration_us: overall_duration.as_micros() as u64,
                total_stops: self.timetable.stop_count(),
                total_routes: self.timetable.routes().len(),
                prefetch_duration_us: self.timetable.prefetch_duration_us(),
            }),
        }
    }

    /// Profile routing: find all Pareto-optimal journeys in a departure time window.
    ///
    /// This implements the RAPTOR Profile algorithm which computes optimal
    /// journeys for a range of departure times instead of a single time.
    pub async fn route_profile(
        &'a self,
        depart_after: Time,
        depart_before: Time,
        start_location: LatLng,
        target_location: LatLng,
        max_distance_meters: Option<f64>,
        max_candidate_stops_each_side: Option<usize>,
        max_transfers: Option<usize>,
    ) -> SolariProfileResponse {
        // For profile routing, we default to not allowing transfer-only stops
        let allow_transfer_only = false;

        let start_stops = self.nearest_stops(
            start_location,
            max_candidate_stops_each_side,
            max_distance_meters,
            allow_transfer_only,
        );
        let target_stops = self.nearest_stops(
            target_location,
            max_candidate_stops_each_side,
            max_distance_meters,
            allow_transfer_only,
        );

        if start_stops.is_empty() || target_stops.is_empty() {
            return SolariProfileResponse {
                status: ResponseStatus::NoRouteFound,
                itineraries: vec![],
                stats: None,
            };
        }

        // Calculate walking costs
        let origin_costs: Vec<(usize, u32)> = start_stops
            .iter()
            .map(|stop| {
                (
                    stop.id(),
                    (FAKE_WALK_SPEED_SECONDS_PER_METER
                        * stop.location().distance(&start_location).rad()
                        * EARTH_RADIUS_APPROX) as u32,
                )
            })
            .collect();

        let target_costs: Vec<(usize, u32)> = target_stops
            .iter()
            .map(|stop| {
                (
                    stop.id(),
                    (FAKE_WALK_SPEED_SECONDS_PER_METER
                        * stop.location().distance(&target_location).rad()
                        * EARTH_RADIUS_APPROX) as u32,
                )
            })
            .collect();

        // Create profile router context
        let mut context = ProfileRouterContext::new(
            &self.timetable,
            origin_costs,
            target_costs.clone(),
            max_transfers,
            (depart_after, depart_before),
        );

        // Run the profile RAPTOR algorithm
        context.route_profile(start_location);

        // Extract results
        let results = context.extract_results();

        if results.is_empty() {
            return SolariProfileResponse {
                status: ResponseStatus::NoRouteFound,
                itineraries: vec![],
                stats: None,
            };
        }

        // Convert results to itineraries
        let itineraries: Vec<SolariItinerary> = results
            .iter()
            .filter_map(|result| {
                self.unwind_profile_itinerary(
                    &context,
                    result,
                    &target_costs,
                    start_location,
                    target_location,
                )
            })
            .collect();

        SolariProfileResponse {
            status: ResponseStatus::Ok,
            itineraries,
            stats: None, // Profile RAPTOR doesn't have Range RAPTOR stats
        }
    }

    /// True Range RAPTOR: iterative profile routing with preserved state.
    ///
    /// This implements the Range RAPTOR algorithm from the original paper.
    /// Instead of running fresh RAPTOR queries for each departure time, we:
    /// 1. Create ONE RouterContext and pre-allocate all data structures
    /// 2. Iterate backward through departure times (latest to earliest)
    /// 3. Only mark origin stops if arrival time improves
    /// 4. Only process marked stops (incremental routing)
    /// 5. Labels are preserved between iterations - we never reinitialize
    ///
    /// This results in ~80x speedup: first iteration does full RAPTOR (~4500 nodes),
    /// subsequent iterations do minimal work (~10-50 nodes) as most labels are unchanged.
    pub async fn route_profile_iterative(
        &'a self,
        depart_after: Time,
        depart_before: Time,
        start_location: LatLng,
        target_location: LatLng,
        step_seconds: u32,
        max_distance_meters: Option<f64>,
        max_candidate_stops_each_side: Option<usize>,
        max_transfers: Option<usize>,
    ) -> SolariProfileResponse {
        let allow_transfer_only = false;

        let start_stops = self.nearest_stops(
            start_location,
            max_candidate_stops_each_side,
            max_distance_meters,
            allow_transfer_only,
        );
        let target_stops = self.nearest_stops(
            target_location,
            max_candidate_stops_each_side,
            max_distance_meters,
            allow_transfer_only,
        );

        if start_stops.is_empty() || target_stops.is_empty() {
            return SolariProfileResponse {
                status: ResponseStatus::NoRouteFound,
                itineraries: vec![],
                stats: None,
            };
        }

        let target_costs: Vec<(usize, u32)> = target_stops
            .iter()
            .map(|stop| {
                (
                    stop.id(),
                    (FAKE_WALK_SPEED_SECONDS_PER_METER
                        * stop.location().distance(&target_location).rad()
                        * EARTH_RADIUS_APPROX) as u32,
                )
            })
            .collect();

        let max_steps = max_transfers.map(|t| t + 1);
        let max_rounds = max_steps.unwrap_or(6) + 1; // +1 for round 0 (origins)

        // === RANGE RAPTOR: Create ONE context and PRESERVE it across all iterations ===
        let mut context = RouterContext {
            best_times_per_round: Vec::new(),
            marked_stops: Vec::new(),
            marked_routes: Vec::new(),
            marked_route_ids: Vec::new(),
            marked_stop_ids: Vec::new(),
            timetable: &self.timetable,
            targets: target_costs.clone(),
            max_steps,
            max_step_delta: Some(2),
            step_log: vec![InternalStep {
                previous_step: 0usize,
                from: InternalStepLocation::Location(LatLng::from_degrees(0.0, 0.0)),
                to: InternalStepLocation::Location(LatLng::from_degrees(0.0, 0.0)),
                route: None,
                round: 0,
                departure: Time::epoch(),
                arrival: Time::epoch(),
                trip: None,
            }],
            best_target_arrival: None,
            warm_best_times: None, // Not needed - we preserve labels directly
            current_query_departure: depart_before.clone(),
            previous_trip_departures: std::collections::HashMap::new(),
        };

        // Pre-allocate all rounds
        context.init_range_raptor(max_rounds);

        // Track Pareto-optimal results
        let mut all_itineraries: Vec<SolariItinerary> = Vec::new();
        let mut best_target_arrival: Option<Time> = None;

        // Statistics
        let mut iteration_count = 0u32;
        let mut work_iterations = 0u32;
        let mut total_nodes_traversed = 0usize;
        let mut iteration_stats: Vec<RangeIterationStats> = Vec::new();
        let search_start = Instant::now();

        // Iterate from latest to earliest departure time
        let mut current_dep_time = depart_before.epoch_seconds();
        let t_start = depart_after.epoch_seconds();

        // Pre-compute walk costs to each origin stop for event-driven iteration
        // We need this because the previous_trip_departures cache stores trip departure
        // times at stops, but we need dep_time such that arrival_at_stop <= previous_dep
        let walk_costs: std::collections::HashMap<usize, u32> = start_stops
            .iter()
            .map(|s| {
                let cost = (FAKE_WALK_SPEED_SECONDS_PER_METER
                    * s.location().distance(&start_location).rad()
                    * EARTH_RADIUS_APPROX) as u32;
                (s.id(), cost)
            })
            .collect();

        while current_dep_time >= t_start {
            let iteration_start = Instant::now();
            let dep_time = Time::from_epoch_seconds(current_dep_time);
            iteration_count += 1;

            // Mark origin stops for this departure time
            // This only marks stops where the new arrival time improves
            let any_marked = context.mark_origins_for_departure(dep_time.clone(), start_location, &start_stops);

            // With event-driven iterations, we should always have work to do
            // (we only jump to times where a trip changes)
            // The first iteration populates the cache, subsequent ones should always have marked origins
            if !any_marked && iteration_count > 1 {
                // This shouldn't happen with event-driven - log for debugging
                trace!(
                    "Range RAPTOR: no origins marked at iteration {} (dep={})",
                    iteration_count, current_dep_time
                );
            }

            work_iterations += 1;

            // Run incremental RAPTOR (only processes marked stops)
            let (nodes_updated, rounds_completed) = context.route_incremental().await;
            total_nodes_traversed += nodes_updated;

            // Log iteration stats
            trace!(
                "Range RAPTOR iteration {}: dep={}, nodes_updated={}, rounds={}",
                iteration_count,
                dep_time.epoch_seconds(),
                nodes_updated,
                rounds_completed
            );

            // Only check for journeys if we actually updated some nodes
            // This avoids expensive pick_best_itineraries() calls when nothing changed
            let (best, found_journey) = if nodes_updated > 0 {
                let best = self.pick_best_itineraries(&context, &target_costs);
                let found = !best.is_empty();
                (best, found)
            } else {
                (Vec::new(), false)
            };

            let iteration_duration_us = iteration_start.elapsed().as_micros() as u64;

            // Record iteration stats
            iteration_stats.push(RangeIterationStats {
                iteration: iteration_count,
                departure_epoch: current_dep_time as u64,
                nodes_updated,
                rounds_completed,
                found_journey,
                duration_us: iteration_duration_us,
            });

            if found_journey {
                let arrival_time = best[0].final_time;
                let arrival_with_walk = arrival_time.plus_seconds(
                    target_costs
                        .iter()
                        .find(|(id, _)| {
                            context.best_times_per_round.iter().any(|round| {
                                round[*id].as_ref().map(|it| it.final_time == arrival_time).unwrap_or(false)
                            })
                        })
                        .map(|(_, cost)| *cost)
                        .unwrap_or(0),
                );

                // Only add if this improves arrival time (Pareto-optimal)
                let dominated = if let Some(best_arr) = best_target_arrival {
                    arrival_with_walk.epoch_seconds() >= best_arr.epoch_seconds()
                } else {
                    false
                };

                if !dominated {
                    // Unwind the itinerary
                    let itinerary = self.unwind_itinerary(
                        &context,
                        &best[0],
                        dep_time,
                        &target_costs,
                        start_location,
                        target_location,
                        false, // use_valhalla
                        false, // include_intermediate_stops
                    );

                    // Update best_target_arrival for Pareto filtering
                    if best_target_arrival.is_none()
                        || arrival_with_walk.epoch_seconds() < best_target_arrival.unwrap().epoch_seconds()
                    {
                        best_target_arrival = Some(arrival_with_walk);
                    }

                    // Also update context's best_target_arrival for target pruning
                    context.best_target_arrival = best_target_arrival;

                    all_itineraries.push(itinerary);
                }
            }

            // Clear marks for next iteration (but PRESERVE labels!)
            context.clear_marks();

            // Event-driven iteration: jump to next time when a trip changes
            // For each (stop_id, route_id) -> previous_dep in the cache, the next interesting
            // dep_time is previous_dep - walk_cost[stop_id], because we need:
            //   arrival_at_stop = dep_time + walk_cost <= previous_dep
            // We take the max of these values (closest time in the past)
            // Only consider routes from origin stops (those in walk_costs)
            // The cache contains all routes from all explored stops, but we only care
            // about when trips change at origin stops (round 1)
            let next_dep_time = context
                .previous_trip_departures
                .iter()
                .filter_map(|((stop_id, _route_id), &dep)| {
                    // Only consider origin stops
                    if let Some(&walk_cost) = walk_costs.get(stop_id) {
                        if dep > 0 && dep < current_dep_time {
                            // The next interesting dep_time is when arrival_at_stop <= previous_dep
                            Some(dep.saturating_sub(walk_cost))
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                })
                .max()
                .unwrap_or(0);

            if next_dep_time < t_start || next_dep_time == 0 {
                break;
            }
            current_dep_time = next_dep_time;
        }

        let skipped_count = iteration_count - work_iterations;
        let total_duration_us = search_start.elapsed().as_micros() as u64;
        let avg_nodes = if work_iterations > 0 {
            total_nodes_traversed as f64 / work_iterations as f64
        } else {
            0.0
        };

        info!(
            "Range RAPTOR: {} iterations ({} skipped, {} with work), {} total nodes, {} results, avg {:.1} nodes/work-iter",
            iteration_count,
            skipped_count,
            work_iterations,
            total_nodes_traversed,
            all_itineraries.len(),
            avg_nodes
        );

        // Build stats
        let stats = RangeRaptorStats {
            total_iterations: iteration_count,
            skipped_iterations: skipped_count,
            work_iterations,
            total_nodes: total_nodes_traversed,
            avg_nodes_per_iteration: avg_nodes,
            total_duration_us,
            iterations: Some(iteration_stats),
        };

        // Reverse to get chronological order (earliest departure first)
        all_itineraries.reverse();

        if all_itineraries.is_empty() {
            return SolariProfileResponse {
                status: ResponseStatus::NoRouteFound,
                itineraries: vec![],
                stats: Some(stats),
            };
        }

        SolariProfileResponse {
            status: ResponseStatus::Ok,
            itineraries: all_itineraries,
            stats: Some(stats),
        }
    }

    /// Reconstructs a full itinerary from a profile RAPTOR result.
    fn unwind_profile_itinerary(
        &'a self,
        context: &ProfileRouterContext<'a, T>,
        result: &ProfileResult,
        _target_costs: &[(usize, u32)],
        _start_location: LatLng,
        _target_location: LatLng,
    ) -> Option<SolariItinerary> {
        let step_log = context.step_log();
        let mut legs: Vec<SolariLeg> = Vec::new();

        // Walk backwards through the step log
        let mut step_cursor = result.journey_ref;

        while step_cursor != 0 {
            let step = &step_log[step_cursor];

            let (from_stop, from_location) = match &step.from {
                ProfileStepLocation::Stop(stop) => {
                    let loc = stop.location();
                    (
                        stop.metadata(context.timetable()).name.clone(),
                        [loc.lat.deg(), loc.lng.deg()],
                    )
                }
                ProfileStepLocation::Location(loc) => (None, [loc.lat.deg(), loc.lng.deg()]),
            };

            let (to_stop, to_location) = match &step.to {
                ProfileStepLocation::Stop(stop) => {
                    let loc = stop.location();
                    (
                        stop.metadata(context.timetable()).name.clone(),
                        [loc.lat.deg(), loc.lng.deg()],
                    )
                }
                ProfileStepLocation::Location(loc) => (None, [loc.lat.deg(), loc.lng.deg()]),
            };

            if step.route.is_some() {
                // Transit leg
                let trip = step.trip.as_ref().unwrap();
                let trip_meta = trip.metadata(context.timetable());

                legs.push(SolariLeg::Transit {
                    start_time: crate::api::DateTime(OffsetDateTime::from_unix_timestamp(
                        step.departure.epoch_seconds() as i64,
                    )
                    .expect("Invalid Unix timestamp")),
                    end_time: crate::api::DateTime(OffsetDateTime::from_unix_timestamp(
                        step.arrival.epoch_seconds() as i64,
                    )
                    .expect("Invalid Unix timestamp")),
                    start_location: crate::api::LatLng {
                        lat: from_location[0],
                        lon: from_location[1],
                        stop: from_stop,
                    },
                    end_location: crate::api::LatLng {
                        lat: to_location[0],
                        lon: to_location[1],
                        stop: to_stop,
                    },
                    transit_route: trip_meta.route_name.clone(),
                    transit_agency: trip_meta.agency_name.clone(),
                    route_shape: None, // TODO: Add shape clipping
                    stops: None,
                    intermediate_stops: None,
                });
            } else if step.round > 0 {
                // Transfer leg (not the initial walk)
                legs.push(SolariLeg::Transfer {
                    start_time: crate::api::DateTime(OffsetDateTime::from_unix_timestamp(
                        step.departure.epoch_seconds() as i64,
                    )
                    .expect("Invalid Unix timestamp")),
                    end_time: crate::api::DateTime(OffsetDateTime::from_unix_timestamp(
                        step.arrival.epoch_seconds() as i64,
                    )
                    .expect("Invalid Unix timestamp")),
                    start_location: crate::api::LatLng {
                        lat: from_location[0],
                        lon: from_location[1],
                        stop: from_stop,
                    },
                    end_location: crate::api::LatLng {
                        lat: to_location[0],
                        lon: to_location[1],
                        stop: to_stop,
                    },
                    route_shape: None, // TODO: Add transfer path from transfer graph
                });
            }
            // Skip the initial walk from origin (round 0) - it's implicit

            step_cursor = step.previous_step;
        }

        // Reverse to get chronological order
        legs.reverse();

        if legs.is_empty() {
            return None;
        }

        // Use station-to-station times (like Standard RAPTOR)
        // Get the first leg's start time and location
        let (first_start_time, first_start_location) = match &legs[0] {
            SolariLeg::Transit { start_time, start_location, .. } => (start_time.clone(), start_location.clone()),
            SolariLeg::Transfer { start_time, start_location, .. } => (start_time.clone(), start_location.clone()),
        };

        // Get the last leg's end time and location
        let (last_end_time, last_end_location) = match &legs[legs.len() - 1] {
            SolariLeg::Transit { end_time, end_location, .. } => (end_time.clone(), end_location.clone()),
            SolariLeg::Transfer { end_time, end_location, .. } => (end_time.clone(), end_location.clone()),
        };

        let duration_seconds = last_end_time.0.unix_timestamp() - first_start_time.0.unix_timestamp();

        Some(SolariItinerary {
            start_location: first_start_location,
            end_location: last_end_location,
            start_time: first_start_time,
            end_time: last_end_time,
            duration_seconds,
            legs,
        })
    }

    fn unwind_itinerary(
        &'a self,
        context: &RouterContext<'a, T>,
        itinerary: &InternalItinerary,
        route_start_time: Time,
        target_costs: &[(usize, u32)],
        start_location: LatLng,
        target_location: LatLng,
        use_valhalla: bool,
        include_intermediate_stops: bool,
    ) -> SolariItinerary {
        let mut steps = vec![];
        let mut step_cursor = itinerary.last_step;
        {
            let step = &context.step_log[step_cursor];
            let from = if let InternalStepLocation::Stop(stop) = step.to {
                stop
            } else {
                panic!();
            };
            let to = if let InternalStepLocation::Stop(stop) = step.to {
                stop
            } else {
                panic!();
            };
            let from_location = from.location();
            let last_leg_cost = target_costs
                .iter()
                .find(|(target, _cost)| target == &to.id())
                .map(|(_target, cost)| *cost)
                .expect("Target cost not found");
            steps.push((
                Step::End(EndStep {
                    last_stop: from.metadata(&self.timetable).name.clone(),
                    last_stop_latlng: [from_location.lat.deg(), from_location.lng.deg()],
                    last_stop_departure_epoch_seconds: step.arrival.epoch_seconds() as u64,
                    end_latlng: [target_location.lat.deg(), target_location.lng.deg()],
                    end_epoch_seconds: (step.arrival.epoch_seconds() + last_leg_cost) as u64,
                }),
                step_cursor,
            ));
        }
        while context.step_log[step_cursor].previous_step != 0 {
            let step = &context.step_log[step_cursor];
            let to = if let InternalStepLocation::Stop(stop) = step.to {
                stop
            } else {
                panic!();
            };
            let from = if let InternalStepLocation::Stop(stop) = step.from {
                stop
            } else {
                panic!();
            };
            let to_location = to.location();
            let from_location = from.location();

            steps.push((
                if step.route.is_none() {
                    Step::Transfer(TransferStep {
                        from_stop: from.metadata(&self.timetable).name.clone(),
                        from_stop_latlng: [from_location.lat.deg(), from_location.lng.deg()],
                        to_stop: to.metadata(&self.timetable).name.clone(),
                        to_stop_latlng: [to_location.lat.deg(), to_location.lng.deg()],
                        departure_epoch_seconds: step.departure.epoch_seconds() as u64,
                        arrival_epoch_seconds: step.arrival.epoch_seconds() as u64,
                    })
                } else {
                    let to_location = to.location();
                    let from_location = from.location();

                    let shape = self.clip_shape(step);

                    // Find stop_seq for departure and arrival stops
                    let trip = step.trip.unwrap();
                    let route = step.route.as_ref().unwrap();
                    let route_stops = route.route_stops(&self.timetable);

                    let departure_stop_seq = route_stops
                        .iter()
                        .find(|rs| rs.stop(&self.timetable).id() == from.id())
                        .map(|rs| rs.stop_seq())
                        .unwrap_or(0);

                    let arrival_stop_seq = route_stops
                        .iter()
                        .find(|rs| rs.stop(&self.timetable).id() == to.id())
                        .map(|rs| rs.stop_seq())
                        .unwrap_or(0);

                    Step::Trip(TripStep {
                        on_route: trip
                            .metadata(&self.timetable)
                            .route_name
                            .clone(),
                        agency: trip
                            .metadata(&self.timetable)
                            .agency_name
                            .clone(),
                        departure_stop: from.metadata(&self.timetable).name.clone(),
                        departure_stop_latlng: [from_location.lat.deg(), from_location.lng.deg()],
                        departure_epoch_seconds: step.departure.epoch_seconds() as u64,
                        arrival_stop: to.metadata(&self.timetable).name.clone(),
                        arrival_stop_latlng: [to_location.lat.deg(), to_location.lng.deg()],
                        arrival_epoch_seconds: step.arrival.epoch_seconds() as u64,
                        shape,
                        trip_index: Some(trip.trip_index()),
                        departure_stop_seq,
                        arrival_stop_seq,
                    })
                },
                step_cursor,
            ));
            step_cursor = step.previous_step;
        }
        let end_time = if let Some((Step::End(end), _)) = steps.first() {
            end.end_epoch_seconds
        } else {
            panic!("First step is not a Begin step.");
        };
        // Create search context only if we have a transfer graph and use_valhalla is enabled
        let mut search_context = if use_valhalla {
            self.transfer_graph
                .as_ref()
                .map(|tg| TransferGraphSearcher::new(tg.clone()))
        } else {
            None
        };

        let legs = steps
            .iter()
            .rev()
            .filter_map(|(step, _)| match step {
                Step::Trip(trip) => {
                    // Collect all stops if requested (departure, intermediate, arrival)
                    let (stops, intermediate_stops) = if include_intermediate_stops {
                        trip.trip_index.map(|trip_idx| {
                            let trip_obj = &self.timetable.route_trips()[trip_idx];
                            let stop_times = trip_obj.stop_times(&self.timetable);

                            // Get ALL stops between departure and arrival (inclusive)
                            let all_stops: Vec<crate::api::TripStop> = stop_times
                                .iter()
                                .filter(|st| {
                                    let seq = st.route_stop(&self.timetable).stop_seq();
                                    seq >= trip.departure_stop_seq && seq <= trip.arrival_stop_seq
                                })
                                .map(|st| {
                                    let route_stop = st.route_stop(&self.timetable);
                                    let stop = route_stop.stop(&self.timetable);
                                    let loc = stop.location();
                                    crate::api::TripStop {
                                        location: crate::api::LatLng {
                                            lat: loc.lat.deg(),
                                            lon: loc.lng.deg(),
                                            stop: self.timetable.stop_metadata(stop).name.clone(),
                                        },
                                        arrival_time: OffsetDateTime::from_unix_timestamp(
                                            st.arrival().epoch_seconds() as i64,
                                        )
                                        .expect("Invalid Unix timestamp")
                                        .into(),
                                        departure_time: OffsetDateTime::from_unix_timestamp(
                                            st.departure().epoch_seconds() as i64,
                                        )
                                        .expect("Invalid Unix timestamp")
                                        .into(),
                                    }
                                })
                                .collect();

                            // Get intermediate stops only (excluding first and last)
                            let intermediate: Vec<crate::api::IntermediateStop> = if all_stops.len() > 2 {
                                all_stops[1..all_stops.len()-1].to_vec()
                            } else {
                                vec![]
                            };

                            let stops_opt = if all_stops.is_empty() { None } else { Some(all_stops) };
                            let intermediate_opt = if intermediate.is_empty() { None } else { Some(intermediate) };
                            (stops_opt, intermediate_opt)
                        }).unwrap_or((None, None))
                    } else {
                        (None, None)
                    };

                    Some(SolariLeg::Transit {
                        start_time: OffsetDateTime::from_unix_timestamp(
                            trip.departure_epoch_seconds as i64,
                        )
                        .expect("Invalid Unix timestamp")
                        .into(),
                        end_time: OffsetDateTime::from_unix_timestamp(
                            trip.arrival_epoch_seconds as i64,
                        )
                        .expect("Invalid Unix timestamp")
                        .into(),
                        start_location: crate::api::LatLng {
                            lat: trip.departure_stop_latlng[0],
                            lon: trip.departure_stop_latlng[1],
                            stop: trip.departure_stop.clone(),
                        },
                        end_location: crate::api::LatLng {
                            lat: trip.arrival_stop_latlng[0],
                            lon: trip.arrival_stop_latlng[1],
                            stop: trip.arrival_stop.clone(),
                        },
                        transit_route: trip.on_route.clone(),
                        transit_agency: trip.agency.clone(),
                        route_shape: trip.shape.clone(),
                        stops,
                        intermediate_stops,
                    })
                },
                Step::Transfer(transfer) => {
                    let from_coord = Coord {
                        y: transfer.from_stop_latlng[0],
                        x: transfer.from_stop_latlng[1],
                    };
                    let to_coord = Coord {
                        y: transfer.to_stop_latlng[0],
                        x: transfer.to_stop_latlng[1],
                    };
                    // Use Valhalla transfer path if available and enabled, otherwise create a straight line
                    let transfer_shape = if let (Some(tg), Some(ref mut ctx)) =
                        (if use_valhalla { self.transfer_graph.as_ref() } else { None }, &mut search_context)
                    {
                        match tg.transfer_path(ctx, &from_coord, &to_coord) {
                            Ok(transfer_path) => Some(transfer_path.shape),
                            Err(err) => {
                                error!(
                                    "Failed to calculate transfer path: {}, step: {:?}",
                                    err, transfer
                                );
                                None
                            }
                        }
                    } else {
                        // Generate a simple straight-line polyline
                        Some(polyline::encode_coordinates(
                            vec![from_coord, to_coord],
                            5,
                        ).unwrap_or_default())
                    };
                    Some(SolariLeg::Transfer {
                        start_time: OffsetDateTime::from_unix_timestamp(
                            transfer.departure_epoch_seconds as i64,
                        )
                        .expect("Invalid Unix timestamp")
                        .into(),
                        end_time: OffsetDateTime::from_unix_timestamp(
                            transfer.arrival_epoch_seconds as i64,
                        )
                        .expect("Invalid Unix timestamp")
                        .into(),
                        start_location: crate::api::LatLng {
                            lat: transfer.from_stop_latlng[0],
                            lon: transfer.from_stop_latlng[1],
                            stop: transfer.from_stop.clone(),
                        },
                        end_location: crate::api::LatLng {
                            lat: transfer.to_stop_latlng[0],
                            lon: transfer.to_stop_latlng[1],
                            stop: transfer.to_stop.clone(),
                        },
                        route_shape: transfer_shape,
                    })
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        // Extract stop names and times from first and last legs
        let (first_stop_name, first_leg_start_time) = legs.first().map(|leg| match leg {
            SolariLeg::Transit { start_location, start_time, .. } => (start_location.stop.clone(), start_time.clone()),
            SolariLeg::Transfer { start_location, start_time, .. } => (start_location.stop.clone(), start_time.clone()),
        }).unwrap_or((None, OffsetDateTime::from_unix_timestamp(route_start_time.epoch_seconds() as i64)
            .expect("Invalid Unix timestamp").into()));

        let (last_stop_name, last_leg_end_time) = legs.last().map(|leg| match leg {
            SolariLeg::Transit { end_location, end_time, .. } => (end_location.stop.clone(), end_time.clone()),
            SolariLeg::Transfer { end_location, end_time, .. } => (end_location.stop.clone(), end_time.clone()),
        }).unwrap_or((None, OffsetDateTime::from_unix_timestamp(end_time as i64)
            .expect("Invalid Unix timestamp").into()));

        let duration_seconds = last_leg_end_time.0.unix_timestamp() - first_leg_start_time.0.unix_timestamp();

        SolariItinerary {
            start_location: crate::api::LatLng {
                lat: start_location.lat.deg(),
                lon: start_location.lng.deg(),
                stop: first_stop_name,
            },
            end_location: crate::api::LatLng {
                lat: target_location.lat.deg(),
                lon: target_location.lng.deg(),
                stop: last_stop_name,
            },
            start_time: first_leg_start_time,
            end_time: last_leg_end_time,
            duration_seconds,
            legs,
        }
    }

    fn cost_scaling_final_transfer(
        &self,
        context: &RouterContext<'a, T>,
        itinerary: &InternalItinerary,
        scalar: f64,
    ) -> u32 {
        let last_step = &context.step_log[itinerary.last_step];
        if last_step.trip.is_none() {
            let last_step_duration =
                last_step.arrival.epoch_seconds() - last_step.departure.epoch_seconds();
            let scaled = last_step_duration as f64 * scalar;
            return last_step.departure.epoch_seconds() + scaled as u32;
        } else {
            return last_step.arrival.epoch_seconds();
        }
    }

    fn pick_best_itineraries(
        &self,
        context: &RouterContext<'a, T>,
        target_costs: &[(usize, u32)],
    ) -> Vec<InternalItinerary> {
        let best_round_count = if let Some(round_count) = context.fewest_rounds_to_target() {
            round_count
        } else {
            return Vec::new();
        };

        let mut itineraries = HashSet::new();

        let walking_scalars = [0.5, 1.0, 2.0];

        let mut best_arrival_per_scenario: Vec<Option<Time>> = vec![None; walking_scalars.len()];
        let max_round = match (context.max_step_delta, context.max_steps) {
            (None, None) => context.best_times_per_round.len(),
            (None, Some(transfers)) => context.best_times_per_round.len().min(transfers),
            (Some(delta), None) => context
                .best_times_per_round
                .len()
                .min(best_round_count + delta),
            (Some(delta), Some(transfers)) => context
                .best_times_per_round
                .len()
                .min(best_round_count + delta)
                .min(transfers),
        };
        for round in 0..max_round {
            for (walking_scalar_idx, walking_scalar) in walking_scalars.iter().enumerate() {
                if let Some((itinerary, _)) = target_costs
                    .iter()
                    .filter_map(|(target_id, cost)| {
                        context.best_times_per_round[round as usize][*target_id]
                            .as_ref()
                            .map(|it| (it, *cost as f64 * walking_scalar))
                    })
                    .filter(|(it, _)| context.step_log[it.last_step].route.is_some())
                    .min_by_key(|(it, cost)| {
                        self.cost_scaling_final_transfer(context, *it, *walking_scalar)
                            + *cost as u32
                    })
                {
                    if let Some(previous_best_time) =
                        &mut best_arrival_per_scenario[walking_scalar_idx]
                    {
                        if &itinerary.final_time < previous_best_time {
                            *previous_best_time = itinerary.final_time;
                            itineraries.insert(itinerary.clone());
                        }
                    } else {
                        best_arrival_per_scenario[walking_scalar_idx] = Some(itinerary.final_time);
                        itineraries.insert(itinerary.clone());
                    }
                }
            }
        }

        let mut itineraries: Vec<_> = itineraries.into_iter().collect();
        itineraries.sort_by(|a, b| {
            if a.final_time < b.final_time {
                Ordering::Less
            } else if a.final_time > b.final_time {
                Ordering::Greater
            } else if context.step_log[a.last_step].round < context.step_log[b.last_step].round {
                Ordering::Less
            } else if context.step_log[a.last_step].round > context.step_log[b.last_step].round {
                Ordering::Greater
            } else {
                Ordering::Equal
            }
        });
        itineraries
    }

    fn clip_shape(&'a self, step: &InternalStep) -> Option<String> {
        if let Some(route) = &step.route {
            if let Some(shape) = self.timetable.route_shape(route) {
                let departure_stop_distance = if let InternalStepLocation::Stop(stop) = step.from {
                    route
                        .route_stops(&self.timetable)
                        .iter()
                        .filter(|route_stop| route_stop.stop(&self.timetable).id() == stop.id())
                        .next()
                        .map(|route_stop| route_stop.distance_along_route())?
                } else {
                    return None;
                };
                let arrival_stop_distance = if let InternalStepLocation::Stop(stop) = step.to {
                    route
                        .route_stops(&self.timetable)
                        .iter()
                        .filter(|route_stop| route_stop.stop(&self.timetable).id() == stop.id())
                        .next()
                        .map(|route_stop| route_stop.distance_along_route())?
                } else {
                    return None;
                };
                let mut coords = shape
                    .iter()
                    .skip_while(|coord| {
                        coord
                            .distance_along_shape()
                            .map(|dist| dist.is_nan() || dist < departure_stop_distance)
                            .unwrap_or(true)
                    })
                    .take_while(|coord| {
                        coord
                            .distance_along_shape()
                            .map(|dist| dist.is_nan() || dist < arrival_stop_distance)
                            .unwrap_or(true)
                    })
                    .map(|coord| Coord {
                        x: coord.lon(),
                        y: coord.lat(),
                    })
                    .collect::<Vec<_>>();

                if coords.is_empty() {
                    let points: Vec<Coord> = shape
                        .iter()
                        .map(|coord| Coord {
                            x: coord.lon(),
                            y: coord.lat(),
                        })
                        .collect();
                    let start =
                        Point::new(step.from.latlng().lng.deg(), step.from.latlng().lat.deg());
                    let end = Point::new(step.to.latlng().lng.deg(), step.to.latlng().lat.deg());
                    if let (Some((start_idx, start_point)), Some((end_idx, end_point))) = (
                        Self::closest_point(&start, &points),
                        Self::closest_point(&end, &points),
                    ) {
                        coords = shape
                            .iter()
                            .skip(start_idx + 1)
                            .take(end_idx - start_idx)
                            .map(|coord| Coord {
                                x: coord.lon(),
                                y: coord.lat(),
                            })
                            .collect();
                        coords.insert(0, start_point.0);
                        coords.push(end_point.0);
                    }
                }

                let line_string = LineString::new(coords);
                return polyline::encode_coordinates(line_string, 5).ok();
            } else {
                // No shape available - generate synthetic shape from stop locations
                return self.generate_synthetic_shape(step, route);
            }
        };
        None
    }

    /// Generate a synthetic shape by connecting stop locations with straight lines
    fn generate_synthetic_shape(&'a self, step: &InternalStep, route: &Route) -> Option<String> {
        let from_stop_id = if let InternalStepLocation::Stop(stop) = step.from {
            stop.id()
        } else {
            return None;
        };
        let to_stop_id = if let InternalStepLocation::Stop(stop) = step.to {
            stop.id()
        } else {
            return None;
        };

        let route_stops = route.route_stops(&self.timetable);

        // Find the indices of departure and arrival stops
        let from_idx = route_stops
            .iter()
            .position(|rs| rs.stop(&self.timetable).id() == from_stop_id)?;
        let to_idx = route_stops
            .iter()
            .position(|rs| rs.stop(&self.timetable).id() == to_stop_id)?;

        if from_idx >= to_idx {
            return None;
        }

        // Collect coordinates from all stops between departure and arrival (inclusive)
        let coords: Vec<Coord> = route_stops[from_idx..=to_idx]
            .iter()
            .map(|rs| {
                let loc = rs.stop(&self.timetable).location();
                Coord {
                    x: loc.lng.deg(),
                    y: loc.lat.deg(),
                }
            })
            .collect();

        if coords.len() < 2 {
            return None;
        }

        let line_string = LineString::new(coords);
        polyline::encode_coordinates(line_string, 5).ok()
    }

    fn closest_point(target: &Point, points: &Vec<Coord>) -> Option<(usize, Point)> {
        let (idx, closest) = points
            .windows(2)
            .map(|window| Line::new(window[0], window[1]))
            .map(|line| line.closest_point(target))
            .enumerate()
            .reduce(|a, b| {
                let closest = a.1.best_of_two(&b.1, *target);
                if a.1 == closest {
                    a
                } else {
                    b
                }
            })?;
        let closest = match closest {
            geo::Closest::Intersection(point) => point,
            geo::Closest::SinglePoint(point) => point,
            geo::Closest::Indeterminate => return None,
        };
        return Some((idx, closest));
    }
}

#[derive(Debug, Clone)]
struct InternalStep<'a> {
    previous_step: usize,
    round: u32,
    from: InternalStepLocation<'a>,
    to: InternalStepLocation<'a>,
    route: Option<Route>,
    departure: Time,
    arrival: Time,
    trip: Option<Trip>,
}

#[derive(Debug, Clone, Hash, PartialEq, Eq)]
struct InternalItinerary {
    last_step: usize,
    final_time: Time,
    /// The departure time that achieved this arrival (for Range RAPTOR).
    /// Used to track which departure time found this journey.
    departure_time: Time,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum StopMark {
    Unmarked,
    Marked,
    MarkedForTransfersOnly,
}

#[derive(Debug, Clone, Serialize)]
pub struct BeginStep {
    pub begin_latlng: [f64; 2],
    pub begin_epoch_seconds: u64,
    pub first_stop: String,
    pub first_stop_latlng: [f64; 2],
    pub first_stop_arrival_epoch_seconds: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct TripStep {
    pub on_route: Option<String>,
    pub agency: Option<String>,
    pub departure_stop: Option<String>,
    pub departure_stop_latlng: [f64; 2],
    pub departure_epoch_seconds: u64,
    pub arrival_stop: Option<String>,
    pub arrival_stop_latlng: [f64; 2],
    pub arrival_epoch_seconds: u64,
    pub shape: Option<String>,
    // Internal fields for intermediate stops reconstruction
    #[serde(skip)]
    pub trip_index: Option<usize>,
    #[serde(skip)]
    pub departure_stop_seq: usize,
    #[serde(skip)]
    pub arrival_stop_seq: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct TransferStep {
    pub from_stop: Option<String>,
    pub from_stop_latlng: [f64; 2],
    pub to_stop: Option<String>,
    pub to_stop_latlng: [f64; 2],
    pub departure_epoch_seconds: u64,
    pub arrival_epoch_seconds: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct EndStep {
    pub last_stop: Option<String>,
    pub last_stop_latlng: [f64; 2],
    pub last_stop_departure_epoch_seconds: u64,
    pub end_latlng: [f64; 2],
    pub end_epoch_seconds: u64,
}

#[derive(Debug, Clone, Serialize)]
pub enum Step {
    Begin(BeginStep),
    Trip(TripStep),
    Transfer(TransferStep),
    End(EndStep),
}

pub struct RouterContext<'a, T: Timetable<'a>> {
    best_times_per_round: Vec<Vec<Option<InternalItinerary>>>,
    marked_stops: Vec<Vec<StopMark>>,
    marked_routes: Vec<RefCell<Vec<TripStopTime>>>,
    /// Track which routes were marked in each round (for selective reset optimization).
    /// Instead of resetting all 60k+ routes, we only reset the ones that were actually marked.
    marked_route_ids: Vec<RefCell<Vec<usize>>>,
    /// Track which stops were marked in each round (for selective iteration optimization).
    /// Instead of iterating all 44k+ stops, we only process the ones that were actually marked.
    marked_stop_ids: Vec<RefCell<Vec<usize>>>,
    timetable: &'a T,
    targets: Vec<(usize, u32)>,
    max_steps: Option<usize>,
    max_step_delta: Option<usize>,
    step_log: Vec<InternalStep<'a>>,
    /// Best known arrival time at any target stop (including walking cost to destination).
    /// Used for target pruning optimization - stops on a route can be skipped if arrival >= this value.
    best_target_arrival: Option<Time>,
    /// Warm start: best arrival times from previous iterations (for iterative rRAPTOR).
    /// If set, we skip updating stops where arrival >= warm_best_times[stop_id].
    /// This is an owned Vec to avoid lifetime issues - cloned for each iteration.
    warm_best_times: Option<Vec<Option<Time>>>,
    /// The current query departure time (for Range RAPTOR).
    /// This is the time the user wants to depart, used to track which departure time found each journey.
    current_query_departure: Time,
    /// Cache for Range RAPTOR optimization: stores the departure time of the trip
    /// BEFORE the currently marked trip for each (stop_id, route_id).
    /// If new not_before > previous_departure, the same trip is still valid,
    /// so we skip the route entirely (arrivals would be identical).
    previous_trip_departures: std::collections::HashMap<(usize, usize), u32>,
}

/// Statistics from a RAPTOR routing execution.
pub struct RouteStats {
    /// Total number of stop updates (nodes traversed).
    pub nodes_traversed: usize,
    /// Number of rounds executed.
    pub rounds_executed: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub enum InternalStepLocation<'a> {
    Stop(&'a Stop),
    Location(LatLng),
}

impl<'a> InternalStepLocation<'a> {
    pub fn latlng(&'a self) -> LatLng {
        match self {
            InternalStepLocation::Stop(stop) => stop.location(),
            InternalStepLocation::Location(latlng) => latlng.clone(),
        }
    }
}

/// Timing breakdown for a single round.
struct DoRoundTimings {
    init_us: u64,
    reset_routes_us: u64,
    mark_routes_us: u64,
    trips_examined: usize,
    routes_checked: usize,
    scan_routes_us: u64,
    target_pruned_stops: usize,
    transfers_us: u64,
}

/// Result of a single RAPTOR round.
struct DoRoundResult {
    /// Whether any stops were marked (i.e., round made progress).
    has_marked_stops: bool,
    /// Number of stops marked via transit.
    marked_stops: usize,
    /// Number of transfers processed.
    marked_transfers: usize,
    /// Detailed timing breakdown.
    timings: DoRoundTimings,
}

impl<'a, 'b, T: Timetable<'a>> RouterContext<'a, T>
where
    'b: 'a,
{
    fn fewest_rounds_to_target(&self) -> Option<usize> {
        for (round, best_times) in self.best_times_per_round.iter().enumerate() {
            if self.targets.iter().any(|(id, _)| best_times[*id].is_some()) {
                return Some(round);
            }
        }
        None
    }

    /// Recalculate the best arrival time at any target stop (including walking cost).
    /// Called when a target stop is updated to maintain the cached value.
    fn update_best_target_arrival(&mut self) {
        let mut best: Option<Time> = None;
        for round_times in &self.best_times_per_round {
            for (target_id, walking_cost) in &self.targets {
                if let Some(arrival) = &round_times[*target_id] {
                    let total_time = arrival.final_time.plus_seconds(*walking_cost);
                    if best.is_none() || total_time < best.unwrap() {
                        best = Some(total_time);
                    }
                }
            }
        }
        self.best_target_arrival = best;
    }

    /// Clear all stop marks for the next Range RAPTOR iteration.
    /// This preserves the labels (best_times_per_round) but resets which stops are marked.
    /// Optimization: only reset stops that were actually marked (O(marked) instead of O(44k × rounds))
    fn clear_marks(&mut self) {
        // Reset only stops that were marked
        for round in 0..self.marked_stop_ids.len() {
            let ids = self.marked_stop_ids[round].borrow();
            for &stop_id in ids.iter() {
                self.marked_stops[round][stop_id] = StopMark::Unmarked;
            }
        }
        // Clear the ID lists for fresh tracking
        for round in 0..self.marked_stop_ids.len() {
            self.marked_stop_ids[round].borrow_mut().clear();
        }
    }

    fn maybe_update_arrival_time_and_route(
        &mut self,
        round: u32,
        from: &InternalStepLocation<'a>,
        departure_time: Time,
        to: &InternalStepLocation<'a>,
        arrival_time: Time,
        via: Option<Route>,
        on_trip: Option<Trip>,
        previous_step: usize,
    ) -> bool {
        let mut marked = false;
        let mut step_log_idx = None;
        if let InternalStepLocation::Stop(stop) = to {
            // WARM START PRUNING: If we have warm_best_times from previous iterations,
            // skip this stop if we can't improve on the known best arrival time.
            if let Some(ref warm_times) = self.warm_best_times {
                if let Some(warm_best) = warm_times[stop.id()] {
                    if arrival_time >= warm_best {
                        // This arrival is no better than what we already know from previous iterations
                        return false;
                    }
                }
            }

            for best_times in &mut self.best_times_per_round.iter_mut().skip(round as usize) {
                let is_best = if let Some(previous_best) = &best_times[stop.id()] {
                    let fastest = &arrival_time < &previous_best.final_time;
                    let equal_and_shorter = {
                        &arrival_time == &previous_best.final_time
                            && round <= self.step_log[previous_best.last_step].round
                            && departure_time > self.step_log[previous_best.last_step].departure
                    };
                    if fastest {
                        true
                    } else if equal_and_shorter {
                        trace!("Equal and shorter, same round");
                        true
                    } else {
                        false
                    }
                } else {
                    true
                };
                if is_best {
                    let latest_step = InternalStep {
                        round,
                        from: from.clone(),
                        to: to.clone(),
                        route: via,
                        trip: on_trip,
                        departure: departure_time.clone(),
                        arrival: arrival_time.clone(),
                        previous_step,
                    };

                    if step_log_idx.is_none() {
                        // For transit legs, rounds should be strictly increasing.
                        // For transfers (with the fix enabled), they can be in the same round as the previous transit.
                        let is_transit_leg = latest_step.route.is_some();
                        let check_round = if USE_TRANSFER_FIX {
                            round > 0 && is_transit_leg && self.step_log[previous_step].round >= round
                        } else {
                            round > 0 && self.step_log[previous_step].round >= round
                        };
                        if check_round {
                            error!("Rounds are not advancing in maybe_update_arrival_time_and_route: {}, {}, {}", round, self.step_log[previous_step].round, is_transit_leg);
                        }
                        step_log_idx = Some(self.step_log.len());
                        self.step_log.push(latest_step);
                    }

                    best_times[stop.id()] = Some(InternalItinerary {
                        final_time: arrival_time.clone(),
                        last_step: step_log_idx.expect("Logic error: Step log index not updated"),
                        departure_time: self.current_query_departure.clone(),
                    });

                    marked = true
                }
            }
            if marked {
                // Track if this stop was previously unmarked (for selective iteration optimization)
                let was_unmarked = self.marked_stops[round as usize][stop.id()] == StopMark::Unmarked;
                self.marked_stops[round as usize][stop.id()] = StopMark::Marked;

                // Add to marked_stop_ids if newly marked (avoid duplicates)
                if was_unmarked {
                    self.marked_stop_ids[round as usize].borrow_mut().push(stop.id());
                }

                // Update best_target_arrival if this stop is a target
                if self.targets.iter().any(|(id, _)| *id == stop.id()) {
                    self.update_best_target_arrival();
                }
            }
        }
        marked
    }

    async fn init(
        &mut self,
        time: Time,
        start_location: LatLng,
        starts: &[&'a Stop],
        skip_walk_cost: bool,
    ) {
        self.best_times_per_round
            .push(vec![None; self.timetable.stop_count()]);
        self.marked_stops
            .push(vec![StopMark::Unmarked; self.timetable.stop_count()]);
        self.marked_routes.push(RefCell::new(vec![
            TripStopTime::marked();
            self.timetable.routes().len()
        ]));
        self.marked_route_ids.push(RefCell::new(Vec::with_capacity(1000)));
        self.marked_stop_ids.push(RefCell::new(Vec::with_capacity(1000)));

        let start_costs: HashMap<usize, u32> = starts
            .iter()
            .enumerate()
            .map(|(i, start)| {
                (
                    i,
                    if skip_walk_cost {
                        0
                    } else {
                        (FAKE_WALK_SPEED_SECONDS_PER_METER
                            * start.location().distance(&start_location).rad()
                            * EARTH_RADIUS_APPROX) as u32
                    },
                )
            })
            .collect();
        for (stop_option_index, stop) in starts.iter().enumerate() {
            if let Some(cost) = start_costs.get(&stop_option_index) {
                self.maybe_update_arrival_time_and_route(
                    0u32,
                    &InternalStepLocation::Location(start_location),
                    time.clone(),
                    &InternalStepLocation::Stop(stop),
                    time.clone().plus_seconds(*cost),
                    None,
                    None,
                    0,
                );
            }
        }
    }

    fn earliest_trip_from(&self, route_stop: &RouteStop, not_before: &Time) -> Option<Trip> {
        let trips = route_stop.route(self.timetable).route_trips(self.timetable);
        let position = match trips.binary_search_by_key(not_before, |trip| {
            trip.stop_times(self.timetable)[route_stop.stop_seq()].departure()
        }) {
            Ok(position) => position,
            Err(position) => position,
        };
        if position >= trips.len() {
            None
        } else {
            Some(trips[position])
        }
    }

    async fn do_round(&mut self, round: u32) -> DoRoundResult {
        let mut marked_stops_total = 0usize;

        // === INIT PHASE ===
        let init_start = Instant::now();
        {
            while round as usize + 1 >= self.best_times_per_round.len() {
                self.best_times_per_round.push(
                    self.best_times_per_round
                        .last()
                        .cloned()
                        .expect("Logic error, best_times_per_round is empty."),
                );
                self.marked_stops
                    .push(vec![StopMark::Unmarked; self.timetable.stop_count()]);
                self.marked_routes.push(RefCell::new(vec![
                    TripStopTime::marked();
                    self.timetable.routes().len()
                ]));
                self.marked_route_ids.push(RefCell::new(Vec::with_capacity(1000)));
                self.marked_stop_ids.push(RefCell::new(Vec::with_capacity(1000)));
            }
        }
        let init_us = init_start.elapsed().as_micros() as u64;

        // === RESET ROUTES PHASE ===
        // Only reset routes that were marked in the previous use of this round.
        // This is O(marked_routes) instead of O(all_routes) - typically 10-100 vs 60k.
        let reset_routes_start = Instant::now();
        {
            let marked_ids = self.marked_route_ids[round as usize].borrow();
            let mut new_marked_routes = self.marked_routes[round as usize].borrow_mut();
            for &route_id in marked_ids.iter() {
                new_marked_routes[route_id] = TripStopTime::marked();
            }
        }
        // Clear the list for fresh marking in this round
        self.marked_route_ids[round as usize].borrow_mut().clear();
        let reset_routes_us = reset_routes_start.elapsed().as_micros() as u64;

        // === MARK ROUTES PHASE ===
        // Optimization: iterate only stops that were marked in previous round (O(marked) instead of O(44k))
        let mark_routes_start = Instant::now();
        let mut total_routes_checked = 0usize;
        let mut total_trips_examined = 0usize;
        let mut total_cache_hits = 0usize;
        {
            let mut new_marked_routes = self.marked_routes[round as usize].borrow_mut();
            let mut marked_route_ids_for_round = self.marked_route_ids[round as usize].borrow_mut();
            let prev_marked_stop_ids = self.marked_stop_ids[round as usize - 1].borrow();

            for &stop_id in prev_marked_stop_ids.iter() {
                // Only process stops that are still Marked (not already processed)
                if self.marked_stops[round as usize - 1][stop_id] != StopMark::Marked {
                    continue;
                }
                self.marked_stops[round as usize - 1][stop_id] = StopMark::MarkedForTransfersOnly;

                // Range RAPTOR optimization: use cache for round 1 (origin stops)
                // to skip routes where the same trip is still valid (no earlier departure)
                let (routes_checked, trips_examined, cache_hits) = if round == 1 {
                    Self::explore_routes_for_marked_stop(
                        self.timetable,
                        &mut *new_marked_routes,
                        &mut *marked_route_ids_for_round,
                        self.timetable.stop(stop_id),
                        &self.best_times_per_round[round as usize - 1][stop_id]
                            .as_ref()
                            .unwrap()
                            .final_time,
                        Some(&mut self.previous_trip_departures),
                    )
                } else {
                    Self::explore_routes_for_marked_stop(
                        self.timetable,
                        &mut *new_marked_routes,
                        &mut *marked_route_ids_for_round,
                        self.timetable.stop(stop_id),
                        &self.best_times_per_round[round as usize - 1][stop_id]
                            .as_ref()
                            .unwrap()
                            .final_time,
                        None,
                    )
                };
                total_routes_checked += routes_checked;
                total_trips_examined += trips_examined;
                total_cache_hits += cache_hits;
            }
        }
        let mark_routes_us = mark_routes_start.elapsed().as_micros() as u64;

        // === SCAN ROUTES PHASE ===
        let scan_routes_start = Instant::now();
        let mut marked_stops_count = 0usize;
        let mut target_pruned_stops = 0usize;

        // Optimization: use marked_route_ids list directly instead of filtering 60k routes
        // Collect into owned Vec to avoid borrow issues with mutable calls in the loop
        let mut marked_routes: Vec<(usize, TripStopTime)> = {
            let route_ids = self.marked_route_ids[round as usize].borrow();
            let routes_data = self.marked_routes[round as usize].borrow();
            route_ids
                .iter()
                .map(|&id| (id, routes_data[id].clone()))
                .collect()
        };
        // Sort the marked routes for deterministic ordering.
        marked_routes.sort_by_key(|(_, trip_stop_time)| trip_stop_time.route_stop_seq);

        {

            for (route_id, departure) in marked_routes {
                // Note: routes with trip_index == usize::MAX are already filtered out above
                let route = self.timetable.route(route_id);
                let mut current_trip: Option<(Trip, RouteStop)> = None;
                let mut found_first_stop = false;
                let mut departure_stop_seq = 0usize;

                for route_stop in route.route_stops(self.timetable) {
                    if route_stop.id() == departure.route_stop(self.timetable).id() {
                        found_first_stop = true;
                    }
                    if !found_first_stop {
                        departure_stop_seq += 1;
                        continue;
                    }
                    if let Some((current_trip, current_trip_start)) = &mut current_trip {
                        let departure_trip_stop_time =
                            &current_trip.stop_times(self.timetable)[departure_stop_seq];
                        let previous_step = if let Some(previous_step) = self
                            .best_times_per_round[round as usize - 1]
                            [departure.route_stop(self.timetable).id()]
                        .as_ref()
                        .map(|step| step.last_step.clone())
                        {
                            previous_step
                        } else {
                            error!(
                                "No best time for stop {:?}",
                                departure.route_stop(self.timetable)
                            );
                            continue;
                        };
                        let to_stop = route_stop.stop(self.timetable);
                        let arrival_at_stop = current_trip.stop_times(self.timetable)[route_stop.stop_seq()].arrival();

                        // Target pruning: if we already have a better arrival at the destination,
                        // skip remaining stops on this route since they can't improve the result.
                        if let Some(best_target) = self.best_target_arrival {
                            if arrival_at_stop >= best_target {
                                // Count remaining stops that we're pruning
                                let total_route_stops = route.route_stops(self.timetable).len();
                                let remaining = total_route_stops.saturating_sub(route_stop.stop_seq() + 1);
                                target_pruned_stops += remaining;
                                break;
                            }
                        }

                        if self.maybe_update_arrival_time_and_route(
                            round,
                            &InternalStepLocation::Stop(
                                current_trip_start.stop(self.timetable),
                            ),
                            departure_trip_stop_time.departure(),
                            &InternalStepLocation::Stop(to_stop),
                            arrival_at_stop,
                            Some(current_trip.route(self.timetable)),
                            Some(current_trip.clone()),
                            previous_step,
                        ) {
                            marked_stops_count += 1;

                            if let Some(trip) = self.earliest_trip_from(
                                departure.route_stop(self.timetable),
                                &self.best_times_per_round[round as usize - 1]
                                    [departure.route_stop(self.timetable).id()]
                                .as_ref()
                                .unwrap()
                                .final_time,
                            ) {
                                if trip.stop_times(self.timetable)[route_stop.stop_seq()]
                                    .arrival()
                                    < self.best_times_per_round[round as usize - 1]
                                        [departure.route_stop(self.timetable).id()]
                                    .as_ref()
                                    .unwrap()
                                    .final_time
                                {
                                    *current_trip = trip;
                                }
                            }
                        }
                    }

                    if current_trip.is_none() {
                        current_trip = self
                            .earliest_trip_from(route_stop, &departure.arrival())
                            .map(|trip| (trip, route_stop.clone()));
                    }
                }
            }
        }
        marked_stops_total += marked_stops_count;
        let scan_routes_us = scan_routes_start.elapsed().as_micros() as u64;

        if marked_stops_count == 0 {
            return DoRoundResult {
                has_marked_stops: false,
                marked_stops: 0,
                marked_transfers: 0,
                timings: DoRoundTimings {
                    init_us,
                    reset_routes_us,
                    mark_routes_us,
                    trips_examined: total_trips_examined,
                    routes_checked: total_routes_checked,
                    scan_routes_us,
                    target_pruned_stops,
                    transfers_us: 0,
                },
            };
        }

        // === TRANSFERS PHASE ===
        // Optimization: iterate only marked stops instead of cloning 44k enums and iterating all
        let transfers_start = Instant::now();
        let mut marked_transfers_count = 0usize;

        // Collect marked stop IDs to avoid borrow issues during iteration
        // (we may mark new stops via maybe_update_arrival_time_and_route)
        let stops_to_process: Vec<usize> = self.marked_stop_ids[round as usize]
            .borrow()
            .iter()
            .copied()
            .collect();

        for stop_id in stops_to_process {
            // Skip if stop was unmarked (shouldn't happen but be safe)
            if self.marked_stops[round as usize][stop_id] == StopMark::Unmarked {
                continue;
            }
            let stop = self.timetable.stop(stop_id);

            for transfer in self.timetable.transfers_from(stop_id) {
                let transfer_to = transfer.to(self.timetable);
                let last_step = if let Some(last_step) = self.best_times_per_round[round as usize]
                    [stop.id()]
                .as_ref()
                .map(|transfer| transfer.last_step)
                .clone()
                {
                    last_step
                } else {
                    error!("No transfer for stop {:?}", stop);
                    continue;
                };
                // Don't transfer twice in a row.
                if self.step_log[last_step].route.is_none() {
                    continue;
                }
                let best_arrival_at_transfer_start = self.best_times_per_round[round as usize]
                    [stop.id()]
                .as_ref()
                .unwrap()
                .final_time;
                let arrival_at_transfer_end =
                    best_arrival_at_transfer_start.plus_seconds(transfer.time_seconds());
                // Use current round for transfers so they get explored in the next round.
                // Previously used round + 1, which caused transfer destinations to be
                // placed in marked_stops[round + 1] but the next round reads from
                // marked_stops[round], missing those stops entirely.
                let transfer_round = if USE_TRANSFER_FIX { round } else { round + 1 };
                if self.maybe_update_arrival_time_and_route(
                    transfer_round,
                    &InternalStepLocation::Stop(stop),
                    best_arrival_at_transfer_start,
                    &InternalStepLocation::Stop(transfer_to),
                    arrival_at_transfer_end,
                    None,
                    None,
                    last_step,
                ) {
                    marked_transfers_count += 1;
                }
            }
        }
        let transfers_us = transfers_start.elapsed().as_micros() as u64;

        DoRoundResult {
            has_marked_stops: marked_stops_total > 0 || marked_transfers_count > 0,
            marked_stops: marked_stops_total,
            marked_transfers: marked_transfers_count,
            timings: DoRoundTimings {
                init_us,
                reset_routes_us,
                mark_routes_us,
                trips_examined: total_trips_examined,
                routes_checked: total_routes_checked,
                scan_routes_us,
                target_pruned_stops,
                transfers_us,
            },
        }
    }

    /// Returns (routes_checked, trips_examined, cache_hits)
    ///
    /// Range RAPTOR optimization: The `previous_departures` cache stores the departure time
    /// of the trip BEFORE the currently marked trip for each (stop_id, route_id).
    /// If not_before > previous_departure, the same trip is still the first valid one,
    /// so we skip this route entirely (arrivals would be identical to previous iteration).
    fn explore_routes_for_marked_stop(
        timetable: &'a T,
        marked_routes: &mut [TripStopTime],
        marked_route_ids: &mut Vec<usize>,
        marked_stop: &Stop,
        not_before: &Time,
        mut previous_departures: Option<&mut std::collections::HashMap<(usize, usize), u32>>,
    ) -> (usize, usize, usize) {
        let mut routes_checked = 0usize;
        let mut trips_examined = 0usize;
        let mut cache_hits = 0usize;
        let stop_id = marked_stop.id();

        for stop_route in marked_stop.stop_routes(timetable) {
            let route = stop_route.route(timetable);
            routes_checked += 1;

            let trips = route.route_trips(timetable);
            if trips.is_empty() {
                continue;
            }

            let stop_seq = stop_route.stop_seq();
            let route_id = route.id();
            let was_unmarked = marked_routes[route_id].trip_index == usize::MAX;

            if was_unmarked {
                let cache_key = (stop_id, route_id);

                // Range RAPTOR optimization: check if we can skip this route entirely.
                // If not_before > previous_trip_departure, the same trip is still the first valid one.
                // Since it's the same trip as before, arrivals at all stops will be identical,
                // so there's no point scanning this route - just skip it completely.
                if let Some(prev_deps) = previous_departures.as_ref() {
                    if let Some(&prev_dep) = prev_deps.get(&cache_key) {
                        if not_before.epoch_seconds() > prev_dep {
                            // Same trip as before - skip this route entirely
                            cache_hits += 1;
                            continue;
                        }
                    }
                }

                // Binary search to find first trip departing at or after not_before
                let result = trips.binary_search_by(|trip| {
                    trips_examined += 1;
                    let departure = trip.stop_times(timetable)[stop_seq].departure();
                    if departure < *not_before {
                        std::cmp::Ordering::Less
                    } else {
                        std::cmp::Ordering::Greater
                    }
                });

                // binary_search returns Err(pos) where pos is the insertion point
                let start_idx = match result {
                    Ok(idx) => idx,
                    Err(idx) => idx,
                };

                // Check from start_idx onwards for the first valid trip
                for (i, trip) in trips.iter().enumerate().skip(start_idx) {
                    trips_examined += 1;
                    let trip_stop_time = &trip.stop_times(timetable)[stop_seq];
                    if trip_stop_time.departure() < *not_before {
                        continue;
                    }

                    // The clause after the && here is included for determinism.
                    if trip_stop_time.departure() < marked_routes[route_id].departure()
                        || (trip_stop_time.departure() == marked_routes[route_id].departure()
                            && trip_stop_time.route_stop_seq
                                > marked_routes[route_id].route_stop_seq)
                    {
                        // Track that we're marking this route (for selective reset)
                        if was_unmarked {
                            marked_route_ids.push(route_id);
                        }
                        marked_routes[route_id] = *trip_stop_time;

                        // Update caches for Range RAPTOR optimization
                        if let Some(ref mut prev_deps) = previous_departures {
                            // Store departure time of the trip BEFORE this one
                            let prev_dep = if i > 0 {
                                trips[i - 1].stop_times(timetable)[stop_seq]
                                    .departure()
                                    .epoch_seconds()
                            } else {
                                0 // No previous trip - use 0 (will never skip)
                            };
                            prev_deps.insert(cache_key, prev_dep);
                        }
                        break;
                    }
                }
            } else {
                // Already have a candidate - search backwards from current best
                let max_idx = marked_routes[route_id].trip_index - route.first_route_trip;
                for trip in trips[0..=max_idx].iter().rev() {
                    trips_examined += 1;
                    let trip_stop_time = &trip.stop_times(timetable)[stop_seq];
                    if trip_stop_time.departure() < *not_before {
                        break;
                    }

                    if trip_stop_time.departure() < marked_routes[route_id].departure()
                        || (trip_stop_time.departure() == marked_routes[route_id].departure()
                            && trip_stop_time.route_stop_seq
                                > marked_routes[route_id].route_stop_seq)
                    {
                        marked_routes[route_id] = *trip_stop_time;
                    }
                }
            }
        }
        (routes_checked, trips_examined, cache_hits)
    }

    pub async fn route(&mut self) -> Vec<RoundStats> {
        let mut round = 1; // Zero is reserved for start costs.
        let mut has_marked_stops = true;
        let mut round_stats = Vec::new();

        while has_marked_stops {
            if let Some(max_steps) = self.max_steps {
                if round > max_steps {
                    break;
                }
            }
            if let (Some(max_step_delta), Some(best_rounds_to_target)) =
                (self.max_step_delta, self.fewest_rounds_to_target())
            {
                if round >= best_rounds_to_target + max_step_delta {
                    break;
                }
            }
            let round_start = Instant::now();
            let result = self.do_round(round as u32).await;
            let round_duration = round_start.elapsed();

            round_stats.push(RoundStats {
                round: round as u32,
                marked_stops: result.marked_stops,
                marked_transfers: result.marked_transfers,
                duration_us: round_duration.as_micros() as u64,
                timings: Some(RoundTimings {
                    init_us: result.timings.init_us,
                    reset_routes_us: result.timings.reset_routes_us,
                    mark_routes_us: result.timings.mark_routes_us,
                    trips_examined: result.timings.trips_examined,
                    routes_checked: result.timings.routes_checked,
                    scan_routes_us: result.timings.scan_routes_us,
                    target_pruned_stops: result.timings.target_pruned_stops,
                    transfers_us: result.timings.transfers_us,
                }),
            });

            has_marked_stops = result.has_marked_stops;
            round += 1;
        }

        round_stats
    }

    /// Route and return summary statistics (for iterative rRAPTOR logging).
    pub async fn route_with_stats(&mut self) -> RouteStats {
        let round_stats = self.route().await;
        let nodes_traversed: usize = round_stats.iter().map(|r| r.marked_stops + r.marked_transfers).sum();
        RouteStats {
            nodes_traversed,
            rounds_executed: round_stats.len(),
        }
    }

    // ===== RANGE RAPTOR METHODS =====

    /// Initialize the RouterContext for Range RAPTOR with pre-allocated data structures.
    /// This should be called once before iterating through departure times.
    fn init_range_raptor(&mut self, max_rounds: usize) {
        let stop_count = self.timetable.stop_count();
        let route_count = self.timetable.routes().len();

        // Pre-allocate all rounds
        for _ in 0..max_rounds {
            self.best_times_per_round.push(vec![None; stop_count]);
            self.marked_stops.push(vec![StopMark::Unmarked; stop_count]);
            self.marked_routes.push(RefCell::new(vec![
                TripStopTime::marked();
                route_count
            ]));
            // Pre-allocate with reasonable capacity for typical marking
            self.marked_route_ids.push(RefCell::new(Vec::with_capacity(1000)));
            self.marked_stop_ids.push(RefCell::new(Vec::with_capacity(1000)));
        }
    }

    /// Mark origin stops for a new departure time in Range RAPTOR.
    /// Only marks stops if the new arrival time improves on the existing label.
    /// Returns true if any origin stop was marked (i.e., work needs to be done).
    fn mark_origins_for_departure(
        &mut self,
        dep_time: Time,
        start_location: LatLng,
        starts: &[&'a Stop],
    ) -> bool {
        self.current_query_departure = dep_time.clone();
        let mut any_marked = false;

        for stop in starts {
            let walk_cost = (FAKE_WALK_SPEED_SECONDS_PER_METER
                * stop.location().distance(&start_location).rad()
                * EARTH_RADIUS_APPROX) as u32;
            let arrival_at_stop = dep_time.plus_seconds(walk_cost);

            // Check if this improves the existing label
            let should_update = match &self.best_times_per_round[0][stop.id()] {
                None => true,
                Some(existing) => arrival_at_stop < existing.final_time,
            };

            if should_update {
                // Update the label directly (round 0 = origin)
                self.step_log.push(InternalStep {
                    round: 0,
                    from: InternalStepLocation::Location(start_location),
                    to: InternalStepLocation::Stop(stop),
                    route: None,
                    trip: None,
                    departure: dep_time.clone(),
                    arrival: arrival_at_stop.clone(),
                    previous_step: 0,
                });
                let step_idx = self.step_log.len() - 1;

                self.best_times_per_round[0][stop.id()] = Some(InternalItinerary {
                    final_time: arrival_at_stop,
                    last_step: step_idx,
                    departure_time: dep_time.clone(),
                });
                // Track if this stop was previously unmarked (for selective iteration optimization)
                let was_unmarked = self.marked_stops[0][stop.id()] == StopMark::Unmarked;
                self.marked_stops[0][stop.id()] = StopMark::Marked;
                // Add to marked_stop_ids if newly marked (avoid duplicates)
                if was_unmarked {
                    self.marked_stop_ids[0].borrow_mut().push(stop.id());
                }
                any_marked = true;
            }
        }

        any_marked
    }

    /// Run RAPTOR rounds incrementally, only processing marked stops.
    /// Returns (nodes_updated, rounds_completed).
    async fn route_incremental(&mut self) -> (usize, u32) {
        let mut round = 1;
        let mut total_updates = 0usize;

        // Check if there are any marked stops in round 0 before starting
        // Optimization: use marked_stop_ids instead of iterating all 44k stops
        let mut has_marked_stops = !self.marked_stop_ids[0].borrow().is_empty();

        while has_marked_stops {
            if let Some(max_steps) = self.max_steps {
                if round > max_steps {
                    break;
                }
            }
            if let (Some(max_step_delta), Some(best_rounds_to_target)) =
                (self.max_step_delta, self.fewest_rounds_to_target())
            {
                if round >= best_rounds_to_target + max_step_delta {
                    break;
                }
            }

            let result = self.do_round(round as u32).await;
            total_updates += result.marked_stops + result.marked_transfers;
            has_marked_stops = result.has_marked_stops;
            round += 1;
        }

        // rounds_completed = round - 1 (since we increment before checking)
        (total_updates, (round - 1) as u32)
    }
}
