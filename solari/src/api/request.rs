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

/// Flexible datetime that can be deserialized from either:
/// - An integer (Unix timestamp in milliseconds)
/// - A string (ISO 8601 / RFC 3339 format)
#[derive(Debug, Clone)]
pub struct FlexibleDateTime(pub OffsetDateTime);

impl<'de> serde::Deserialize<'de> for FlexibleDateTime {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        use serde::de::{self, Visitor};

        struct FlexibleDateTimeVisitor;

        impl<'de> Visitor<'de> for FlexibleDateTimeVisitor {
            type Value = FlexibleDateTime;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("an integer (milliseconds timestamp) or a string (ISO 8601)")
            }

            fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                // Interpret as milliseconds timestamp
                let seconds = v / 1000;
                OffsetDateTime::from_unix_timestamp(seconds)
                    .map(FlexibleDateTime)
                    .map_err(|e| de::Error::custom(format!("invalid timestamp {}: {}", v, e)))
            }

            fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                self.visit_i64(v as i64)
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                OffsetDateTime::parse(v, &Rfc3339)
                    .map(FlexibleDateTime)
                    .map_err(|e| de::Error::custom(format!("invalid ISO 8601 datetime '{}': {}", v, e)))
            }
        }

        deserializer.deserialize_any(FlexibleDateTimeVisitor)
    }
}

impl serde::Serialize for FlexibleDateTime {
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

/// Algorithm variant for profile/range routing.
#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ProfileAlgorithm {
    /// Original profile-based approach with Vec storage (O(n) operations).
    /// Computes exact Pareto front in a single pass but slow for large time windows.
    #[default]
    Profile,

    /// Optimized profile-based approach with BTreeMap storage (O(log n) operations).
    /// Same algorithm as Profile but with faster dominance checks.
    ProfileOptimized,

    /// Iterative approach: run standard RAPTOR repeatedly at discrete time steps.
    /// Fast and simple, used by OpenTripPlanner. Resolution limited by step size.
    Iterative,
}

/// Request for profile routing (range of departure times).
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SolariProfileRequest {
    pub from: LatLng,
    pub to: LatLng,

    /// Start of departure time window (earliest allowed departure).
    /// Accepts either Unix timestamp in milliseconds (e.g., 1767977040000)
    /// or ISO 8601 string (e.g., "2026-01-09T09:00:00+01:00").
    #[serde(default)]
    pub depart_after: Option<FlexibleDateTime>,

    /// End of departure time window (latest allowed departure).
    /// Accepts either Unix timestamp in milliseconds (e.g., 1767991440000)
    /// or ISO 8601 string (e.g., "2026-01-09T13:00:00+01:00").
    #[serde(default)]
    pub depart_before: Option<FlexibleDateTime>,

    #[serde(default)]
    pub transfer_mode: TransferMode,
    #[serde(default)]
    pub max_transfers: TransferQuantity,

    /// Algorithm to use for computing Pareto-optimal journeys.
    /// - "profile": Original Vec-based approach (default, slow for 24h windows)
    /// - "profile_optimized": BTreeMap-based approach (faster dominance checks)
    /// - "iterative": Run RAPTOR at discrete time steps (fast, OpenTripPlanner-style)
    #[serde(default)]
    pub algorithm: ProfileAlgorithm,

    /// Step size in seconds for iterative algorithm (default: 60).
    /// Only used when algorithm = "iterative".
    #[serde(default = "default_step_seconds")]
    pub step_seconds: u32,
}

fn default_step_seconds() -> u32 {
    600 // 10 minutes - coarse granularity, very fast
}

impl SolariProfileRequest {
    /// Get the start of departure window
    pub fn get_depart_after(&self) -> Option<OffsetDateTime> {
        self.depart_after.as_ref().map(|dt| dt.0)
    }

    /// Get the end of departure window
    pub fn get_depart_before(&self) -> Option<OffsetDateTime> {
        self.depart_before.as_ref().map(|dt| dt.0)
    }
}
