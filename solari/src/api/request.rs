use std::usize;

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use super::LatLng;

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
    #[serde(
        serialize_with = "time::serde::timestamp::milliseconds::serialize",
        deserialize_with = "time::serde::timestamp::milliseconds::deserialize"
    )]
    pub start_at: OffsetDateTime,

    #[serde(default)]
    pub transfer_mode: TransferMode,
    #[serde(default)]
    pub max_transfers: TransferQuantity,
    /// Number of itineraries to return (default: 1)
    #[serde(default = "default_num_itineraries")]
    pub num_itineraries: usize,
    /// Maximum distance in meters to search for transit stops from origin/destination (default: 1500m)
    #[serde(default = "default_max_distance")]
    pub max_distance: f64,
    /// Whether to use Valhalla for transfer path calculation (default: true)
    /// When false, uses straight-line distance estimation via haversine
    #[serde(default = "default_use_valhalla")]
    pub use_valhalla: bool,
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
