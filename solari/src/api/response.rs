use serde::{Deserialize, Serialize};

use super::SolariItinerary;

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub enum ResponseStatus {
    #[serde(rename = "ok")]
    Ok,
    #[serde(rename = "no_route_found")]
    NoRouteFound,
    #[serde(rename = "too_early")]
    TooEarly,
    #[serde(rename = "too_late")]
    TooLate,
}

/// Detailed timing breakdown for a RAPTOR round.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct RoundTimings {
    /// Time spent initializing vectors (cloning, allocating).
    pub init_us: u64,
    /// Time spent resetting the marked_routes array.
    pub reset_routes_us: u64,
    /// Time spent marking routes from marked stops.
    pub mark_routes_us: u64,
    /// Number of trips examined during route marking.
    pub trips_examined: usize,
    /// Number of routes checked during route marking.
    pub routes_checked: usize,
    /// Time spent scanning routes (the main transit phase).
    pub scan_routes_us: u64,
    /// Number of stops pruned by target pruning (arrival >= best target arrival).
    pub target_pruned_stops: usize,
    /// Time spent processing transfers.
    pub transfers_us: u64,
}

/// Statistics for a single RAPTOR round.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct RoundStats {
    /// Round number (1-indexed, 0 is reserved for start costs).
    pub round: u32,
    /// Number of stops marked (reached) in this round via transit.
    pub marked_stops: usize,
    /// Number of transfers processed in this round.
    pub marked_transfers: usize,
    /// Duration of this round in microseconds.
    pub duration_us: u64,
    /// Detailed timing breakdown (optional).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timings: Option<RoundTimings>,
}

/// Statistics for a single itinerary search.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct ItineraryStats {
    /// Which itinerary this is (0-indexed).
    pub index: usize,
    /// Per-round statistics (only included for first itinerary).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rounds: Option<Vec<RoundStats>>,
    /// Total duration of the RAPTOR search in microseconds.
    pub raptor_duration_us: u64,
    /// Duration of itinerary unwinding in microseconds.
    pub unwind_duration_us: u64,
    /// Total duration for this itinerary (search + unwind) in microseconds.
    pub total_duration_us: u64,
}

/// Overall search statistics.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct SearchStats {
    /// Per-itinerary statistics.
    pub itineraries: Vec<ItineraryStats>,
    /// Total search duration in microseconds.
    pub total_duration_us: u64,
    /// Total number of stops in the timetable.
    pub total_stops: usize,
    /// Total number of routes in the timetable.
    pub total_routes: usize,
    /// Duration of the initial mmap prefetch in microseconds (if prefetch was performed at startup).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prefetch_duration_us: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct SolariResponse {
    pub status: ResponseStatus,
    pub itineraries: Vec<SolariItinerary>,
    /// Optional search statistics (included when available).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stats: Option<SearchStats>,
}

/// Statistics for a single Range RAPTOR iteration.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct RangeIterationStats {
    /// Iteration number (1-indexed).
    pub iteration: u32,
    /// Departure time being processed (epoch seconds).
    pub departure_epoch: u64,
    /// Number of nodes (stops) updated in this iteration.
    pub nodes_updated: usize,
    /// Number of RAPTOR rounds completed in this iteration.
    pub rounds_completed: u32,
    /// Whether a new Pareto-optimal journey was found in this iteration.
    pub found_journey: bool,
    /// Duration of this iteration in microseconds.
    pub duration_us: u64,
}

/// Statistics for Range RAPTOR search.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct RangeRaptorStats {
    /// Total number of iterations.
    pub total_iterations: u32,
    /// Number of iterations that were skipped (no origin improved).
    pub skipped_iterations: u32,
    /// Number of iterations that did work.
    pub work_iterations: u32,
    /// Total nodes traversed across all iterations.
    pub total_nodes: usize,
    /// Average nodes per work iteration.
    pub avg_nodes_per_iteration: f64,
    /// Total duration in microseconds.
    pub total_duration_us: u64,
    /// Per-iteration statistics (only first N iterations to avoid huge payloads).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub iterations: Option<Vec<RangeIterationStats>>,
}

/// Response for profile routing (range of departure times).
/// Returns all Pareto-optimal journeys across the time range.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct SolariProfileResponse {
    pub status: ResponseStatus,
    /// All Pareto-optimal itineraries in the departure time range.
    /// Sorted by departure time (descending) then arrival time (ascending).
    pub itineraries: Vec<SolariItinerary>,
    /// Optional search statistics.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stats: Option<RangeRaptorStats>,
}
