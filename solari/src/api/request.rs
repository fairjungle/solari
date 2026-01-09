use std::usize;

use serde::{Deserialize, Serialize};
use time::{format_description::well_known::Rfc3339, OffsetDateTime};

use super::LatLng;

/// Wrapper for ISO 8601 datetime strings (RFC 3339 format)
#[derive(Debug, Clone)]
pub struct Iso8601DateTime(pub OffsetDateTime);

impl<'de> serde::Deserialize<'de> for Iso8601DateTime {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
        OffsetDateTime::parse(&s, &Rfc3339)
            .map(Iso8601DateTime)
            .map_err(|e| serde::de::Error::custom(format!("invalid ISO 8601 datetime '{}': {}", s, e)))
    }
}

impl serde::Serialize for Iso8601DateTime {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        // Serialize as timestamp milliseconds for consistency
        serializer.serialize_i64(self.0.unix_timestamp() * 1000)
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub enum TransferMode {
    #[serde(rename = "walking")]
    Walking,
    #[serde(rename = "cycling")]
    Cycling,
}

impl Default for TransferMode {
    fn default() -> Self {
        Self::Walking
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct TransferQuantity(pub usize);

impl Default for TransferQuantity {
    fn default() -> Self {
        Self(usize::MAX)
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SolariRequest {
    pub from: LatLng,
    pub to: LatLng,
    /// Unix timestamp in milliseconds (e.g., 1768541160000)
    /// Use either start_at or start_at_iso, not both
    #[serde(
        default,
        serialize_with = "time::serde::timestamp::milliseconds::option::serialize",
        deserialize_with = "time::serde::timestamp::milliseconds::option::deserialize"
    )]
    pub start_at: Option<OffsetDateTime>,
    /// ISO 8601 datetime string (e.g., "2026-01-16T06:26:00+01:00")
    /// Use either start_at or start_at_iso, not both
    #[serde(default)]
    pub start_at_iso: Option<Iso8601DateTime>,

    #[serde(default)]
    pub transfer_mode: TransferMode,
    #[serde(default)]
    pub max_transfers: TransferQuantity,
    /// Minimum number of itineraries to return (default: 1)
    /// When search_until_end_of_day is true, this is the minimum - more may be returned
    #[serde(default = "default_num_itineraries")]
    pub num_itineraries: usize,
    /// Maximum distance in meters to search for transit stops from origin/destination (default: 1500m)
    #[serde(default = "default_max_distance")]
    pub max_distance: f64,
    /// Whether to use Valhalla for transfer path calculation (default: true)
    /// When false, uses straight-line distance estimation via haversine
    #[serde(default = "default_use_valhalla")]
    pub use_valhalla: bool,
    /// Whether to include intermediate stops in transit legs (default: false)
    #[serde(default)]
    pub include_intermediate_stops: bool,
    /// Whether to search for all trips until end of day (midnight in local timezone)
    /// When true, returns at least num_itineraries but continues until no more trips today
    #[serde(default)]
    pub search_until_end_of_day: bool,
    /// Whether to allow transfer-only stops (e.g., metro stations) for departure and arrival
    /// When false (default), only mainline train stations are considered for start/end points
    /// Transfer-only stops are always usable for intermediate transfers regardless of this setting
    #[serde(default)]
    pub allow_transfer_only_endpoints: bool,
}

impl SolariRequest {
    /// Get the start datetime, preferring start_at_iso over start_at
    /// Returns None if neither is provided
    pub fn get_start_datetime(&self) -> Option<OffsetDateTime> {
        self.start_at_iso
            .as_ref()
            .map(|iso| iso.0)
            .or(self.start_at)
    }
}

fn default_use_valhalla() -> bool {
    true
}

fn default_num_itineraries() -> usize {
    1
}

fn default_max_distance() -> f64 {
    1500.0
}

/// Request for profile routing (range of departure times).
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SolariProfileRequest {
    pub from: LatLng,
    pub to: LatLng,

    /// Start of departure time window (earliest allowed departure).
    /// Can be ISO 8601 string or Unix timestamp in milliseconds.
    #[serde(default)]
    pub depart_after: Option<Iso8601DateTime>,
    /// Alternative: Unix timestamp in milliseconds
    #[serde(
        default,
        serialize_with = "time::serde::timestamp::milliseconds::option::serialize",
        deserialize_with = "time::serde::timestamp::milliseconds::option::deserialize"
    )]
    pub depart_after_ts: Option<OffsetDateTime>,

    /// End of departure time window (latest allowed departure).
    /// Can be ISO 8601 string or Unix timestamp in milliseconds.
    #[serde(default)]
    pub depart_before: Option<Iso8601DateTime>,
    /// Alternative: Unix timestamp in milliseconds
    #[serde(
        default,
        serialize_with = "time::serde::timestamp::milliseconds::option::serialize",
        deserialize_with = "time::serde::timestamp::milliseconds::option::deserialize"
    )]
    pub depart_before_ts: Option<OffsetDateTime>,

    #[serde(default)]
    pub transfer_mode: TransferMode,
    #[serde(default)]
    pub max_transfers: TransferQuantity,
}

impl SolariProfileRequest {
    /// Get the start of departure window, preferring ISO string over timestamp
    pub fn get_depart_after(&self) -> Option<OffsetDateTime> {
        self.depart_after.as_ref().map(|iso| iso.0).or(self.depart_after_ts)
    }

    /// Get the end of departure window, preferring ISO string over timestamp
    pub fn get_depart_before(&self) -> Option<OffsetDateTime> {
        self.depart_before.as_ref().map(|iso| iso.0).or(self.depart_before_ts)
    }
}
