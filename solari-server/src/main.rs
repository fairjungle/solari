use std::path::PathBuf;

use clap::{Parser, Subcommand};
use rocket::serde::json::{serde_json, Json};
use rocket::State;
use s2::latlng::LatLng;
use solari::{
    api::{
        request::{ProfileAlgorithm, SolariProfileRequest, SolariRequest},
        response::{SolariProfileResponse, SolariResponse},
    },
    route::Router,
    timetable::{mmap::MmapTimetable, Time},
};
use tracing_subscriber::{fmt, layer::SubscriberExt, util::SubscriberInitExt, EnvFilter};

#[macro_use]
extern crate rocket;

#[post("/v1/plan", data = "<request>")]
async fn plan(
    request: Json<SolariRequest>,
    router: &State<Router<'_, MmapTimetable<'_>>>,
) -> Result<Json<SolariResponse>, rocket::http::Status> {
    match execute_request(&request.0, router.inner()).await {
        Ok(response) => Ok(Json(response)),
        Err(_) => Err(rocket::http::Status::BadRequest),
    }
}

async fn execute_request<'a, T: solari::timetable::Timetable<'a>>(
    request: &SolariRequest,
    router: &'a Router<'a, T>,
) -> Result<SolariResponse, &'static str> {
    let start_datetime = request
        .get_start_datetime()
        .ok_or("Missing start_at or start_at_iso")?;

    let from = LatLng::from_degrees(request.from.lat, request.from.lon);
    let to = LatLng::from_degrees(request.to.lat, request.to.lon);

    let max_transfers = usize::min(5, request.max_transfers.0);
    let num_itineraries = usize::min(100, request.num_itineraries.max(1));
    // Limit max_distance to 50km for performance
    let max_distance = request.max_distance.min(50000.0).max(100.0);

    Ok(router
        .route(
            Time::from_epoch_seconds(start_datetime.unix_timestamp() as u32),
            from,
            to,
            Some(max_distance),
            Some(1000),
            Some(max_transfers),
            Some(num_itineraries),
            request.use_valhalla,
            request.include_intermediate_stops,
            request.search_until_end_of_day,
            request.allow_transfer_only_endpoints,
        )
        .await)
}

/// Profile routing endpoint: find all Pareto-optimal journeys in a time range.
#[post("/v1/plan-range", data = "<request>")]
async fn plan_range(
    request: Json<SolariProfileRequest>,
    router: &State<Router<'_, MmapTimetable<'_>>>,
) -> Result<Json<SolariProfileResponse>, rocket::http::Status> {
    let from = LatLng::from_degrees(request.0.from.lat, request.0.from.lon);
    let to = LatLng::from_degrees(request.0.to.lat, request.0.to.lon);

    let depart_after = request.0.get_depart_after()
        .ok_or(rocket::http::Status::BadRequest)?;
    let depart_before = request.0.get_depart_before()
        .ok_or(rocket::http::Status::BadRequest)?;

    let max_transfers = usize::min(5, request.0.max_transfers.0);

    let t_after = Time::from_epoch_seconds(depart_after.unix_timestamp() as u32);
    let t_before = Time::from_epoch_seconds(depart_before.unix_timestamp() as u32);

    let response = match request.0.algorithm {
        ProfileAlgorithm::Profile | ProfileAlgorithm::ProfileOptimized => {
            // Profile-based approach (ProfileOptimized uses same code, BTreeMap was slower)
            router
                .route_profile(
                    t_after,
                    t_before,
                    from,
                    to,
                    Some(1500f64),
                    Some(1000),
                    Some(max_transfers),
                )
                .await
        }
        ProfileAlgorithm::Iterative => {
            // Iterative approach with state reuse
            router
                .route_profile_iterative(
                    t_after,
                    t_before,
                    from,
                    to,
                    request.0.step_seconds,
                    Some(1500f64),
                    Some(1000),
                    Some(max_transfers),
                )
                .await
        }
    };

    Ok(Json(response))
}

#[derive(Parser)]
#[command(name = "solari-server")]
#[command(about = "Solari transit routing server")]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,

    // Legacy arguments for backward compatibility (no subcommand = serve)
    #[arg(long)]
    base_path: Option<PathBuf>,
    #[arg(long)]
    valhalla_tile_path: Option<PathBuf>,
    #[arg(short, long)]
    port: Option<u16>,
}

#[derive(Subcommand)]
enum Commands {
    /// Start the HTTP server (default if no subcommand given)
    Serve {
        #[arg(long)]
        base_path: PathBuf,
        #[arg(long)]
        valhalla_tile_path: Option<PathBuf>,
        #[arg(short, long)]
        port: Option<u16>,
    },
    /// Execute a single routing query and print result to stdout
    Query {
        #[arg(long)]
        base_path: PathBuf,
        #[arg(long)]
        valhalla_tile_path: Option<PathBuf>,
        /// JSON request (SolariRequest format)
        #[arg(long)]
        request: String,
    },
    /// Execute a range/profile routing query and print result to stdout
    QueryRange {
        #[arg(long)]
        base_path: PathBuf,
        #[arg(long)]
        valhalla_tile_path: Option<PathBuf>,
        /// JSON request (SolariProfileRequest format)
        #[arg(long)]
        request: String,
    },
}

fn main() {
    // Configure tracing to output to stderr so stdout is clean for JSON output
    // Respects RUST_LOG env var (defaults to info if not set)
    let env_filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info"));

    tracing_subscriber::registry()
        .with(env_filter)
        .with(fmt::layer().with_writer(std::io::stderr))
        .init();

    let cli = Cli::parse();

    // Determine which mode to run
    match cli.command {
        Some(Commands::Query {
            base_path,
            valhalla_tile_path,
            request,
        }) => {
            // CLI query mode
            run_query(base_path, valhalla_tile_path, request);
        }
        Some(Commands::QueryRange {
            base_path,
            valhalla_tile_path,
            request,
        }) => {
            // CLI range query mode
            run_query_range(base_path, valhalla_tile_path, request);
        }
        Some(Commands::Serve {
            base_path,
            valhalla_tile_path,
            port,
        }) => {
            // Explicit serve subcommand
            run_server(base_path, valhalla_tile_path, port);
        }
        None => {
            // Legacy mode: no subcommand, use top-level args
            if let Some(base_path) = cli.base_path {
                run_server(base_path, cli.valhalla_tile_path, cli.port);
            } else {
                eprintln!("Error: --base-path is required");
                eprintln!("Usage: solari-server --base-path <PATH>");
                eprintln!("       solari-server serve --base-path <PATH>");
                eprintln!("       solari-server query --base-path <PATH> --request '<JSON>'");
                eprintln!("       solari-server query-range --base-path <PATH> --request '<JSON>'");
                std::process::exit(1);
            }
        }
    }
}

fn run_query(base_path: PathBuf, valhalla_tile_path: Option<PathBuf>, request_json: String) {
    // Parse the request
    let request: SolariRequest = match serde_json::from_str(&request_json) {
        Ok(req) => req,
        Err(e) => {
            eprintln!("Error parsing request JSON: {}", e);
            std::process::exit(1);
        }
    };

    // Open timetable
    let mut timetable = match MmapTimetable::open(&base_path) {
        Ok(tt) => tt,
        Err(e) => {
            eprintln!("Error opening timetable at {:?}: {}", base_path, e);
            std::process::exit(1);
        }
    };

    // Prefetch all mmap data into memory
    timetable.prefetch();

    // Build router
    let router = match Router::new(timetable, valhalla_tile_path) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("Error building router: {}", e);
            std::process::exit(1);
        }
    };

    // Execute query using tokio runtime
    let rt = tokio::runtime::Runtime::new().unwrap();
    let response = match rt.block_on(execute_request(&request, &router)) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("Error executing request: {}", e);
            std::process::exit(1);
        }
    };

    // Print response as JSON
    match serde_json::to_string_pretty(&response) {
        Ok(json) => println!("{}", json),
        Err(e) => {
            eprintln!("Error serializing response: {}", e);
            std::process::exit(1);
        }
    }
}

fn run_query_range(base_path: PathBuf, valhalla_tile_path: Option<PathBuf>, request_json: String) {
    // Parse the request
    let request: SolariProfileRequest = match serde_json::from_str(&request_json) {
        Ok(req) => req,
        Err(e) => {
            eprintln!("Error parsing request JSON: {}", e);
            std::process::exit(1);
        }
    };

    let depart_after = match request.get_depart_after() {
        Some(dt) => dt,
        None => {
            eprintln!("Error: depart_after is required (ISO string or depart_after_ts timestamp)");
            std::process::exit(1);
        }
    };

    let depart_before = match request.get_depart_before() {
        Some(dt) => dt,
        None => {
            eprintln!("Error: depart_before is required (ISO string or depart_before_ts timestamp)");
            std::process::exit(1);
        }
    };

    // Open timetable
    let mut timetable = match MmapTimetable::open(&base_path) {
        Ok(tt) => tt,
        Err(e) => {
            eprintln!("Error opening timetable at {:?}: {}", base_path, e);
            std::process::exit(1);
        }
    };

    // Prefetch all mmap data into memory
    timetable.prefetch();

    // Build router
    let router = match Router::new(timetable, valhalla_tile_path) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("Error building router: {}", e);
            std::process::exit(1);
        }
    };

    let from = LatLng::from_degrees(request.from.lat, request.from.lon);
    let to = LatLng::from_degrees(request.to.lat, request.to.lon);
    let max_transfers = usize::min(5, request.max_transfers.0);

    let t_after = Time::from_epoch_seconds(depart_after.unix_timestamp() as u32);
    let t_before = Time::from_epoch_seconds(depart_before.unix_timestamp() as u32);

    eprintln!("Searching from {:?} to {:?} using algorithm {:?}", depart_after, depart_before, request.algorithm);

    // Execute query using tokio runtime
    let rt = tokio::runtime::Runtime::new().unwrap();
    let start = std::time::Instant::now();
    let response = rt.block_on(async {
        match request.algorithm {
            ProfileAlgorithm::Profile | ProfileAlgorithm::ProfileOptimized => {
                router.route_profile(
                    t_after,
                    t_before,
                    from,
                    to,
                    Some(1500f64),
                    Some(1000),
                    Some(max_transfers),
                ).await
            }
            ProfileAlgorithm::Iterative => {
                router.route_profile_iterative(
                    t_after,
                    t_before,
                    from,
                    to,
                    request.step_seconds,
                    Some(1500f64),
                    Some(1000),
                    Some(max_transfers),
                ).await
            }
        }
    });
    let duration = start.elapsed();

    eprintln!("Profile query completed in {:?}", duration);
    eprintln!("Found {} Pareto-optimal itineraries", response.itineraries.len());

    // Print response as JSON
    match serde_json::to_string_pretty(&response) {
        Ok(json) => println!("{}", json),
        Err(e) => {
            eprintln!("Error serializing response: {}", e);
            std::process::exit(1);
        }
    }
}

fn run_server(base_path: PathBuf, valhalla_tile_path: Option<PathBuf>, port: Option<u16>) {
    let mut timetable = MmapTimetable::open(&base_path).expect("Failed to open timetable");
    // Prefetch all mmap data into memory to avoid page faults during queries
    timetable.prefetch();

    let router = Router::new(timetable, valhalla_tile_path).expect("Failed to build router");

    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let _ = rocket::build()
            .manage(router)
            .configure(rocket::Config::figment().merge(("port", port.unwrap_or(8000))))
            .mount("/", routes![plan, plan_range])
            .launch()
            .await;
    });
}
