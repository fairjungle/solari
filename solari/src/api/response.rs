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

/// Response for profile routing (range of departure times).
/// Returns all Pareto-optimal journeys across the time range.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct SolariProfileResponse {
    pub status: ResponseStatus,
    /// All Pareto-optimal itineraries in the departure time range.
    /// Sorted by departure time (descending) then arrival time (ascending).
    pub itineraries: Vec<SolariItinerary>,
}
