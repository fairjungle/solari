//! Test RAPTOR Profile on Seattle routes
//!
//! Run with: cargo run --bin test_profile_seattle --release

use std::path::PathBuf;
use std::time::Instant;

use s2::latlng::LatLng;
use solari::{
    route::Router,
    timetable::{mmap::MmapTimetable, Time},
};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Seattle downtown (approximate)
    let seattle_downtown = LatLng::from_degrees(47.6062, -122.3321);
    // University of Washington
    let uw = LatLng::from_degrees(47.6553, -122.3035);

    let base_path = PathBuf::from("tests/seattle/output");
    let valhalla_path = PathBuf::from("tests/seattle/valhalla_tiles");

    println!("Opening timetable from {:?}...", base_path);
    let timetable = MmapTimetable::open(&base_path)?;

    let router = Router::new(timetable, Some(valhalla_path))?;

    // June 4, 2025 - 6:00 AM to 6:00 PM (12 hour range)
    // Unix timestamp for 2025-06-04 06:00:00 UTC
    let jun_4_6am = 1749016800u32; // 2025-06-04 06:00:00 UTC
    let jun_4_6pm = jun_4_6am + 12 * 3600; // +12 hours

    println!("\n========================================");
    println!("TEST 1: Standard RAPTOR (single departure)");
    println!("========================================");
    println!("Seattle Downtown -> UW, departing 2025-06-04 06:00 UTC");

    let start = Instant::now();
    let standard_result = router
        .route(
            Time::from_epoch_seconds(jun_4_6am),
            seattle_downtown,
            uw,
            Some(2000.0), // 2km max walk
            Some(100),    // max 100 candidate stops
            Some(5),      // max 5 transfers
            Some(2),      // num itineraries
            false,        // use_valhalla
            false,        // include_intermediate_stops
            false,        // search_until_end_of_day
            false,        // allow_transfer_only_endpoints
        )
        .await;
    let standard_duration = start.elapsed();

    println!("Standard RAPTOR completed in {:?}", standard_duration);
    println!("Status: {:?}", standard_result.status);
    println!("Found {} itineraries", standard_result.itineraries.len());

    for (i, itin) in standard_result.itineraries.iter().enumerate() {
        println!(
            "  Itinerary {}: {} -> {}, {} legs",
            i + 1,
            itin.start_time.0,
            itin.end_time.0,
            itin.legs.len()
        );
    }

    println!("\n========================================");
    println!("TEST 2: RAPTOR Profile (12 hour range)");
    println!("========================================");
    println!("Seattle Downtown -> UW, departing between 06:00 and 18:00 UTC");

    let start = Instant::now();
    let profile_result = router
        .route_profile(
            Time::from_epoch_seconds(jun_4_6am),
            Time::from_epoch_seconds(jun_4_6pm),
            seattle_downtown,
            uw,
            Some(2000.0), // 2km max walk
            Some(100),    // max 100 candidate stops
            Some(5),      // max 5 transfers
        )
        .await;
    let profile_duration = start.elapsed();

    println!("Profile RAPTOR completed in {:?}", profile_duration);
    println!("Status: {:?}", profile_result.status);
    println!("Found {} Pareto-optimal itineraries", profile_result.itineraries.len());

    // Print first 20 results
    let max_show = 20.min(profile_result.itineraries.len());
    for (i, itin) in profile_result.itineraries.iter().take(max_show).enumerate() {
        let duration_mins = itin.duration_seconds / 60;
        println!(
            "  {} | Dep: {} | Arr: {} | Duration: {}min | Legs: {}",
            i + 1,
            itin.start_time.0.format(&time::format_description::well_known::Rfc3339).unwrap(),
            itin.end_time.0.format(&time::format_description::well_known::Rfc3339).unwrap(),
            duration_mins,
            itin.legs.len()
        );
    }
    if profile_result.itineraries.len() > max_show {
        println!("  ... and {} more", profile_result.itineraries.len() - max_show);
    }

    println!("\n========================================");
    println!("TEST 3: Multiple single RAPTOR queries");
    println!("========================================");
    println!("Running 12 queries (one per hour) for comparison...");

    let start = Instant::now();
    let mut single_results = Vec::new();
    for hour in 0..12 {
        let dep_time = jun_4_6am + hour * 3600;
        let result = router
            .route(
                Time::from_epoch_seconds(dep_time),
                seattle_downtown,
                uw,
                Some(2000.0),
                Some(100),
                Some(5),
                Some(2),
                false,
                false,
                false,
                false,
            )
            .await;
        single_results.push((hour, result));
    }
    let multi_single_duration = start.elapsed();

    println!("12 single RAPTOR queries completed in {:?}", multi_single_duration);

    let total_single_itins: usize = single_results.iter().map(|(_, r)| r.itineraries.len()).sum();
    println!("Total itineraries from single queries: {}", total_single_itins);

    println!("\n========================================");
    println!("PERFORMANCE SUMMARY");
    println!("========================================");
    println!("Single RAPTOR query:     {:?}", standard_duration);
    println!("Profile RAPTOR (12h):    {:?}", profile_duration);
    println!("12x Single RAPTOR:       {:?}", multi_single_duration);

    if profile_duration.as_secs_f64() > 0.0 {
        println!(
            "Profile speedup vs 12x:  {:.1}x",
            multi_single_duration.as_secs_f64() / profile_duration.as_secs_f64()
        );
    }
    if standard_duration.as_secs_f64() > 0.0 {
        println!(
            "Profile overhead vs 1x:  {:.1}x",
            profile_duration.as_secs_f64() / standard_duration.as_secs_f64()
        );
    }

    // Verify correctness: Profile RAPTOR should find journeys that arrive at or before
    // the standard RAPTOR result (since profile can pick optimal departure times)
    println!("\n========================================");
    println!("VERIFICATION: Standard vs Profile match");
    println!("========================================");

    if !standard_result.itineraries.is_empty() {
        let std_itin = &standard_result.itineraries[0];
        let std_dep = std_itin.start_time.0.unix_timestamp();
        let std_arr = std_itin.end_time.0.unix_timestamp();
        let std_legs = std_itin.legs.len();

        // Profile RAPTOR picks optimal departure times based on trip schedules.
        // A journey in Profile departing AFTER std_dep but arriving at SAME TIME
        // is actually BETTER (later departure = more flexibility).
        // Find journeys that could serve the same trip window.
        let matching = profile_result.itineraries.iter().find(|p| {
            let p_dep = p.start_time.0.unix_timestamp();
            let p_arr = p.end_time.0.unix_timestamp();
            // Journey must depart within the range starting at std_dep
            // and arrive at or before std_arr (or shortly after)
            p_dep >= std_dep && p_arr <= std_arr + 60 // 1 min tolerance
        });

        match matching {
            Some(m) => {
                println!("Standard RAPTOR (queried dep):    {} -> {} ({} legs)",
                    std_itin.start_time.0.format(&time::format_description::well_known::Rfc3339).unwrap(),
                    std_itin.end_time.0.format(&time::format_description::well_known::Rfc3339).unwrap(),
                    std_legs);
                println!("Profile RAPTOR (optimal dep):     {} -> {} ({} legs)",
                    m.start_time.0.format(&time::format_description::well_known::Rfc3339).unwrap(),
                    m.end_time.0.format(&time::format_description::well_known::Rfc3339).unwrap(),
                    m.legs.len());
                let dep_diff = m.start_time.0.unix_timestamp() - std_dep;
                println!("Profile departs {}s later (optimal waiting reduction)", dep_diff);
                println!("VERIFICATION PASSED");
            }
            None => {
                println!("Standard RAPTOR: {} legs, arr at {}", std_legs, std_arr);
                println!("No profile journey arrives at or before standard.");
                println!("Profile departures near range start:");
                for p in profile_result.itineraries.iter().rev().take(10) {
                    println!("  dep={} arr={} legs={}",
                        p.start_time.0.format(&time::format_description::well_known::Rfc3339).unwrap(),
                        p.end_time.0.format(&time::format_description::well_known::Rfc3339).unwrap(),
                        p.legs.len());
                }
            }
        }
    }

    Ok(())
}
