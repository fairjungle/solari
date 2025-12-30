use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

pub mod request;
pub mod response;

/// A datetime that serializes as both timestamp (milliseconds) and ISO 8601 string
#[derive(Debug, Clone, PartialEq)]
pub struct DateTime(pub OffsetDateTime);

impl Serialize for DateTime {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct;
        let mut state = serializer.serialize_struct("DateTime", 2)?;
        state.serialize_field("timestamp", &(self.0.unix_timestamp() * 1000 + self.0.millisecond() as i64))?;
        state.serialize_field(
            "iso",
            &self.0.format(&time::format_description::well_known::Rfc3339).unwrap_or_default(),
        )?;
        state.end()
    }
}

impl<'de> Deserialize<'de> for DateTime {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct DateTimeHelper {
            timestamp: Option<i64>,
            iso: Option<String>,
        }

        let helper = DateTimeHelper::deserialize(deserializer)?;

        if let Some(ts) = helper.timestamp {
            let secs = ts / 1000;
            let millis = (ts % 1000) as u16;
            let dt = OffsetDateTime::from_unix_timestamp(secs)
                .map_err(serde::de::Error::custom)?
                .replace_millisecond(millis)
                .map_err(serde::de::Error::custom)?;
            return Ok(DateTime(dt));
        }

        if let Some(iso) = helper.iso {
            let dt = OffsetDateTime::parse(&iso, &time::format_description::well_known::Rfc3339)
                .map_err(serde::de::Error::custom)?;
            return Ok(DateTime(dt));
        }

        Err(serde::de::Error::custom("Missing timestamp or iso field"))
    }
}

impl From<OffsetDateTime> for DateTime {
    fn from(dt: OffsetDateTime) -> Self {
        DateTime(dt)
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct LatLng {
    pub lat: f64,
    pub lon: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop: Option<String>,
}

/// A stop along a transit leg (including departure, intermediate, and arrival stops)
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct TripStop {
    pub location: LatLng,
    pub arrival_time: DateTime,
    pub departure_time: DateTime,
}

/// Legacy alias for backwards compatibility
pub type IntermediateStop = TripStop;

impl PartialEq for LatLng {
    fn eq(&self, other: &Self) -> bool {
        let angle_epsiolon = 0.00000001;
        f64::abs(self.lat - other.lat) < angle_epsiolon
            && f64::abs(self.lon - other.lon) < angle_epsiolon
            && self.stop == other.stop
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub enum SolariLeg {
    #[serde(rename = "transit")]
    Transit {
        start_time: DateTime,
        end_time: DateTime,
        start_location: LatLng,
        end_location: LatLng,
        #[serde(skip_serializing_if = "Option::is_none")]
        route_shape: Option<String>,
        transit_route: Option<String>,
        transit_agency: Option<String>,
        /// All stops on this leg (departure, intermediate, arrival) when include_intermediate_stops is true
        #[serde(skip_serializing_if = "Option::is_none")]
        stops: Option<Vec<TripStop>>,
        /// Legacy field - use `stops` instead
        #[serde(skip_serializing_if = "Option::is_none")]
        intermediate_stops: Option<Vec<IntermediateStop>>,
    },
    #[serde(rename = "transfer")]
    Transfer {
        start_time: DateTime,
        end_time: DateTime,
        start_location: LatLng,
        end_location: LatLng,
        route_shape: Option<String>,
    },
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SolariItinerary {
    pub start_location: LatLng,
    pub end_location: LatLng,
    pub start_time: DateTime,
    pub end_time: DateTime,
    /// Total trip duration in seconds (from start_time to end_time)
    pub duration_seconds: i64,
    pub legs: Vec<SolariLeg>,
}

impl PartialEq for SolariItinerary {
    fn eq(&self, other: &Self) -> bool {
        let meta_eq = self.start_location == other.start_location
            && self.end_location == other.end_location
            && self.start_time == other.start_time
            && self.end_time == other.end_time
            && self.legs.len() == other.legs.len();

        if !meta_eq {
            return false;
        }

        // The core problem we're trying to solve here is that it doesn't matter for the purposes of integration testing whether I get onto a bus at stop 1 or stop 2, as long as it's the same bus.
        for (leg1, leg2) in self.legs.iter().zip(other.legs.iter()) {
            let legs_eq = match (leg1, leg2) {
                (
                    SolariLeg::Transit {
                        start_time,
                        end_time,
                        start_location,
                        end_location,
                        route_shape,
                        transit_route,
                        transit_agency,
                        stops: _,
                        intermediate_stops: _,
                    },
                    SolariLeg::Transit {
                        start_time: other_start_time,
                        end_time: other_end_time,
                        start_location: other_start_location,
                        end_location: other_end_location,
                        route_shape: other_route_shape,
                        transit_route: other_transit_route,
                        transit_agency: other_transit_agency,
                        stops: _,
                        intermediate_stops: _,
                    },
                ) => {
                    transit_route == other_transit_route
                        && transit_agency == other_transit_agency
                        && (start_location != other_start_location
                            || start_time == other_start_time)
                        && (end_location != other_end_location || end_time == other_end_time)
                        && (start_location != other_start_location
                            || end_location != other_end_location
                            || route_shape == other_route_shape)
                        && (start_location == other_start_location
                            || end_location == other_end_location)
                }
                (SolariLeg::Transit { .. }, SolariLeg::Transfer { .. }) => false,
                (SolariLeg::Transfer { .. }, SolariLeg::Transit { .. }) => false,
                (
                    SolariLeg::Transfer {
                        start_time,
                        end_time,
                        start_location,
                        end_location,
                        route_shape,
                    },
                    SolariLeg::Transfer {
                        start_time: other_start_time,
                        end_time: other_end_time,
                        start_location: other_start_location,
                        end_location: other_end_location,
                        route_shape: other_route_shape,
                    },
                ) => {
                    (start_location == other_start_location || end_location == other_end_location)
                        && (start_time == other_start_time || end_time == other_end_time)
                        && (start_location != other_start_location
                            || end_location != other_end_location
                            || route_shape == other_route_shape)
                }
            };
            if !legs_eq {
                return false;
            }
        }
        true
    }
}
