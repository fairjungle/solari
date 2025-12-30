# Setting Up Solari Server for France TGV GTFS Data

This guide explains how to set up the Solari transit routing server for France TGV (high-speed rail) GTFS data.

## Quick Start

The recommended way to build timetables is using the `solari-cli` tool:

```bash
# 1. Build the project
cargo build --release

# 2. Build the timetable (IMPORTANT: include --start-date and --num-days)
./target/release/solari-cli build \
  --base-path france_tgv/output \
  --gtfs-path france_tgv \
  --valhalla-tiles france_tgv/valhalla_tiles \
  --start-date 2025-06-01 \
  --num-days 30

# 3. Start the server
./target/release/solari-server \
  --base-path france_tgv/output \
  --valhalla-tile-path france_tgv/valhalla_tiles \
  --port 8080
```

**Critical:** The `--start-date` and `--num-days` parameters are required. Without them, the timetable will build but contain no trip data, resulting in empty routing responses.

## Table of Contents

1. [Prerequisites](#prerequisites)
2. [Data Requirements](#data-requirements)
3. [Valhalla Tiles Setup](#valhalla-tiles-setup)
4. [Directory Structure](#directory-structure)
5. [Building the Timetable](#building-the-timetable)
6. [Running the Server](#running-the-server)
7. [Testing Your Setup](#testing-your-setup)
8. [Troubleshooting](#troubleshooting)

## Prerequisites

### Software Requirements

- **Rust** (latest stable version)
  ```bash
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
  ```

- **Valhalla** routing engine for pedestrian routing
  - Install from: https://github.com/valhalla/valhalla
  - Or use Docker: `docker pull ghcr.io/gis-ops/docker-valhalla/valhalla:latest`

### System Requirements

- At least 8GB RAM (16GB+ recommended for large datasets)
- 10GB+ free disk space for France coverage
- Multi-core CPU recommended for faster timetable building

## Data Requirements

### 1. GTFS Data

You need GTFS (General Transit Feed Specification) data for France TGV:

**Option A: Official SNCF Data**
- Visit: https://data.sncf.com/
- Search for "TGV GTFS" or "horaires TGV"
- Download the GTFS zip file(s)

**Option B: Transport.data.gouv.fr**
- Visit: https://transport.data.gouv.fr/
- Search for TGV or long-distance rail datasets
- Download GTFS format files

**Important GTFS Files Required:**
Your GTFS zip must contain these files:
- `stops.txt` - Train station locations
- `routes.txt` - TGV lines/routes
- `trips.txt` - Individual train trips
- `stop_times.txt` - **Critical!** Arrival/departure times at each stop
- `calendar.txt` or `calendar_dates.txt` - Service schedules
- `agency.txt` - Transit agency info

### 2. Service Date Range

Determine the date range your GTFS data covers:
```bash
# Extract and check calendar.txt
unzip -p your_tgv_gtfs.zip calendar.txt | head -5
```

Note the `start_date` and `end_date` columns (format: YYYYMMDD).

## Valhalla Tiles Setup

Valhalla tiles provide pedestrian routing between transit stops. For France, you need:

### Option 1: Generate Valhalla Tiles for France

**Using OSM Data:**

```bash
# 1. Download France OSM extract
wget https://download.geofabrik.de/europe/france-latest.osm.pbf

# 2. Create Valhalla config
cat > valhalla.json << 'EOF'
{
  "mjolnir": {
    "tile_dir": "valhalla_tiles",
    "admin": "admin.sqlite",
    "timezone": "timezone.sqlite"
  }
}
EOF

# 3. Build tiles using Valhalla
valhalla_build_tiles -c valhalla.json france-latest.osm.pbf

# 4. The tiles will be in ./valhalla_tiles/
```

**Using Docker:**

```bash
# Pull and run Valhalla container
docker run -it --rm \
  -v $(pwd):/data \
  ghcr.io/gis-ops/docker-valhalla/valhalla:latest \
  valhalla_build_tiles \
  -c /data/valhalla.json \
  /data/france-latest.osm.pbf
```

### Option 2: Use Pre-built Tiles

If available, download pre-built Valhalla tiles for France to save time.

## Directory Structure

Create the following directory structure:

```
france_tgv/
├── sncf_tgv.zip              # Your GTFS data
├── params.json               # Build parameters
├── valhalla_tiles/           # Pedestrian routing tiles
│   ├── 0/
│   ├── 1/
│   ├── 2/
│   └── ...
└── output/                   # Generated timetable (created by build)
```

### Create params.json

This file tells Solari which dates to include in the timetable:

```json
{
  "start_date": "2025-06-01",
  "num_days": 30
}
```

**Important:**
- `start_date`: Must be in format YYYY-MM-DD
- Must fall within your GTFS data's service period
- `num_days`: How many days to include (recommend 30-90 for testing)

## Building the Timetable

### Using solari-cli (Recommended)

The `solari-cli` tool is the official production method for building timetables:

```bash
# 1. Build the project
cd /path/to/solari
cargo build --release

# 2. Prepare your data directory
mkdir -p france_tgv
cp your_tgv_gtfs.zip france_tgv/

# 3. Ensure Valhalla tiles are ready
# Place them in a directory like france_tgv/valhalla_tiles/

# 4. Build the timetable with solari-cli
./target/release/solari-cli build \
  --base-path france_tgv/output \
  --gtfs-path france_tgv \
  --valhalla-tiles france_tgv/valhalla_tiles \
  --start-date 2025-06-01 \
  --num-days 30
```

**Command Parameters:**
- `--base-path`: Output directory for timetable files
- `--gtfs-path`: Directory containing GTFS zip file(s), or path to a single zip
- `--valhalla-tiles`: Path to Valhalla tiles directory
- `--start-date`: Start date in YYYY-MM-DD format
- `--num-days`: Number of days to include in timetable
- `--num-threads` (optional): Number of threads for parallel processing (default: 1)

**Important Notes:**
- The `--start-date` and `--num-days` parameters are **required** for a functional timetable
- Without these parameters, the timetable will be built but will contain no trip data
- Choose a date range that falls within your GTFS data's service period
- For France TGV, 30-90 days is typically sufficient

**Verification:**
After building, check that the timetable files were created properly:

```bash
ls -lh france_tgv/output/

# You should see these files with substantial sizes:
# - trip_stop_times (should be multiple MB, not just KB)
# - route_trips (should be multiple MB)
# - stops, routes, stop_routes, etc.
# - metadata.db
# - transfers and transfer_index (if Valhalla tiles provided)
```

If `trip_stop_times` is only a few hundred bytes, the build failed to include trip data.

### Alternative: Using Rust API Directly

Create a build script:

```rust
// build_france_timetable.rs
use std::path::PathBuf;
use solari::timetable::build::timetable_from_feeds;
use chrono::NaiveDate;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let gtfs_dir = PathBuf::from("france_tgv");
    let output_dir = PathBuf::from("france_tgv/output");
    let valhalla_dir = PathBuf::from("france_tgv/valhalla_tiles");

    // Get all GTFS zip files
    let mut zip_files = vec![];
    for entry in std::fs::read_dir(&gtfs_dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) == Some("zip") {
            println!("Found GTFS: {:?}", path);
            zip_files.push(path);
        }
    }

    if zip_files.is_empty() {
        eprintln!("ERROR: No GTFS zip files found in france_tgv/");
        return Ok(());
    }

    // Create output directory
    std::fs::create_dir_all(&output_dir)?;

    // Set your date range
    let start_date = NaiveDate::from_ymd_opt(2025, 6, 1).unwrap();
    let num_days = 30;

    println!("Building timetable:");
    println!("  Date range: {} to {}",
             start_date,
             start_date + chrono::Duration::days(num_days as i64));
    println!("  GTFS files: {}", zip_files.len());
    println!("  Output: {:?}", output_dir);

    // Build the timetable
    timetable_from_feeds(
        &zip_files,
        &output_dir,
        &valhalla_dir,
        Some(start_date),
        Some(num_days),
    ).await?;

    println!("✓ Timetable built successfully!");
    println!("  Location: {:?}", output_dir);

    Ok(())
}
```

Run it:

```bash
# Add to Cargo.toml as a binary or run with cargo-script
cargo run --release -- # your build command
```

## Running the Server

Once your timetable is built:

```bash
# Start the Solari server
./target/release/solari-server \
  --base-path france_tgv/output \
  --valhalla-tile-path france_tgv/valhalla_tiles \
  --port 8080
```

**Server will start on:** `http://localhost:8080`

### Server Configuration

You can customize:
- `--port` - Server port (default: 8080)
- `--base-path` - Path to timetable data
- `--valhalla-tile-path` - Path to Valhalla tiles

### Environment Variables

For logging:
```bash
RUST_LOG=info ./target/release/solari-server \
  --base-path france_tgv/output \
  --valhalla-tile-path france_tgv/valhalla_tiles \
  --port 8080
```

Logging levels: `error`, `warn`, `info`, `debug`, `trace`

## Testing Your Setup

### 1. Health Check

```bash
curl http://localhost:8080/health
```

### 2. Test Routing Query

Paris Gare de Lyon to Lyon Part-Dieu:

```bash
curl -X POST http://localhost:8080/v1/plan \
  -H "Content-Type: application/json" \
  -d '{
    "from": {
      "lat": 48.8445,
      "lon": 2.3737
    },
    "to": {
      "lat": 45.7608,
      "lon": 4.8590
    },
    "start_at": 1717228800000
  }'
```

**Request Parameters:**
- `from` - Origin coordinates (lat/lon)
- `to` - Destination coordinates (lat/lon)
- `start_at` - Unix timestamp in milliseconds

**Generate timestamp:**
```python
import datetime
dt = datetime.datetime(2025, 6, 10, 9, 0, 0, tzinfo=datetime.timezone.utc)
print(int(dt.timestamp() * 1000))  # Milliseconds
```

### 3. Expected Response

Successful response:
```json
{
  "status": "ok",
  "itineraries": [
    {
      "start_location": { "lat": 48.8445, "lon": 2.3737 },
      "end_location": { "lat": 45.7608, "lon": 4.8590 },
      "start_time": 1717228800000,
      "end_time": 1717236900000,
      "legs": [
        {
          "transit": {
            "start_time": 1717229400000,
            "end_time": 1717236200000,
            "start_location": {
              "lat": 48.8445,
              "lon": 2.3737,
              "stop": "Paris Gare de Lyon"
            },
            "end_location": {
              "lat": 45.7608,
              "lon": 4.8590,
              "stop": "Lyon Part-Dieu"
            },
            "transit_route": "TGV 6601",
            "transit_agency": "SNCF"
          }
        }
      ]
    }
  ]
}
```

Empty response (no route found):
```json
{
  "status": "ok",
  "itineraries": []
}
```

## Troubleshooting

### Problem: Empty Itineraries

**Symptoms:** `{"status":"ok","itineraries":[]}`

**Causes & Solutions:**

1. **Date Range Mismatch**
   ```bash
   # Check the date range you used when building
   # Verify against GTFS calendar
   unzip -p france_tgv/sncf_tgv.zip calendar.txt | head
   ```

   **Fix:** Ensure `--start-date` used in `solari-cli build` falls within GTFS service dates

2. **Incomplete Timetable Build - Missing Date Parameters**
   ```bash
   # Check if trip_stop_times was built properly
   ls -lh france_tgv/output/

   # trip_stop_times should be several MB, not just KB
   # If it's only ~456 bytes, the build is missing trip data
   ```

   **Fix:** Rebuild with `--start-date` and `--num-days` parameters:
   ```bash
   ./target/release/solari-cli build \
     --base-path france_tgv/output \
     --gtfs-path france_tgv \
     --valhalla-tiles france_tgv/valhalla_tiles \
     --start-date 2025-06-01 \
     --num-days 30
   ```

   **These parameters are REQUIRED** - without them, the timetable builds but contains no trip data

3. **Missing stop_times.txt**
   ```bash
   # Verify GTFS has stop times
   unzip -l france_tgv/sncf_tgv.zip | grep stop_times.txt
   ```

   **Fix:** Ensure your GTFS download includes `stop_times.txt`

4. **No Service on Query Date**
   - Check if TGV runs on that specific day
   - Try a weekday instead of weekend/holiday
   - Verify using GTFS calendar.txt or calendar_dates.txt

5. **Timestamp Issues**
   ```bash
   # Convert timestamp to verify
   python3 -c "import datetime; print(datetime.datetime.fromtimestamp(1717228800000/1000, tz=datetime.timezone.utc))"
   ```

   **Fix:** Ensure timestamp falls within your timetable date range

### Problem: Server Won't Start

**Error: "Database already open"**
```bash
# Kill any running instances
pkill -f solari-server

# Remove lock files
rm -f france_tgv/output/*.lock
```

**Error: "No such file or directory"**
- Verify all paths exist
- Use absolute paths if relative paths don't work

### Problem: Slow Timetable Build

For large GTFS datasets:

1. **Use Release Mode:**
   ```bash
   cargo build --release  # Much faster than debug
   ```

2. **Increase Threads:**
   ```bash
   # Use multiple threads for faster parallel processing
   ./target/release/solari-cli build \
     --base-path france_tgv/output \
     --gtfs-path france_tgv \
     --valhalla-tiles france_tgv/valhalla_tiles \
     --start-date 2025-06-01 \
     --num-days 30 \
     --num-threads 8
   ```

3. **Reduce Date Range:**
   - Start with 7-14 days for testing
   - Expand to 30-90 days for production

### Problem: Missing Valhalla Tiles

**Error: "Failed to load transfer graph"**

```bash
# Verify tiles exist
ls -R france_tgv/valhalla_tiles/ | head -20

# Should see numbered directories (0/, 1/, 2/, etc.)
```

**Fix:**
1. Ensure Valhalla tiles are properly generated
2. Tiles must cover your GTFS stop locations
3. Use `solari-export-graph` if needed to regenerate transfer graph

### Debugging with Logs

Enable detailed logging:

```bash
# Info level
RUST_LOG=solari=info ./target/release/solari-server ...

# Debug level (shows RAPTOR algorithm details)
RUST_LOG=solari=debug ./target/release/solari-server ...

# Trace level (very verbose)
RUST_LOG=solari=trace ./target/release/solari-server ...
```

Look for these log messages:
- `Found X start stops within search radius`
- `Found X target stops within search radius`
- `RAPTOR Round N: Found X routes to scan`
- `RAPTOR Round N: Marked X new stops via transit`

**If you see "Found 0 routes to scan"**: Your timetable build is incomplete.

## Performance Tuning

### For Production

1. **Memory Mapping**
   - Solari uses memory-mapped files for efficiency
   - Ensure sufficient RAM for your timetable size
   - Rule of thumb: 2-3x the size of your `output/` directory

2. **Server Resources**
   - CPU: 2+ cores recommended
   - RAM: 8GB minimum, 16GB+ for France nationwide
   - Disk: SSD recommended for mmap performance

3. **Date Range Optimization**
   - Smaller date ranges = faster queries
   - Balance freshness vs. performance
   - Consider rebuilding weekly with rolling 30-day windows

### Geographic Coverage

For France-wide coverage including local transit:

1. **Additional GTFS Sources:**
   - Île-de-France Mobilités (Paris region)
   - Regional TER trains
   - Metro systems (Paris, Lyon, Marseille, etc.)

2. **Multiple GTFS Files:**
   - Place all `.zip` files in `france_tgv/` directory
   - Solari will merge them during build
   - Ensure no duplicate `agency_id` values

## API Reference

### POST /v1/plan

Plan a route from origin to destination.

**Request:**
```json
{
  "from": {
    "lat": 48.8566,
    "lon": 2.3522
  },
  "to": {
    "lat": 43.6047,
    "lon": 1.4442
  },
  "start_at": 1717228800000,
  "transfer_mode": "walking",
  "max_transfers": 5
}
```

**Parameters:**
- `from` (required): Origin lat/lon
- `to` (required): Destination lat/lon
- `start_at` (required): Departure time (Unix timestamp ms)
- `transfer_mode` (optional): "walking" or "cycling" (default: "walking")
- `max_transfers` (optional): Maximum number of transfers (default: unlimited)

**Response:**
- `status`: "ok" or error status
- `itineraries`: Array of possible routes, sorted by arrival time
- Each itinerary contains:
  - `start_location`, `end_location`
  - `start_time`, `end_time` (Unix timestamp ms)
  - `legs`: Array of transit and walking segments

## Production Checklist

Before deploying to production:

- [ ] GTFS data is up-to-date and valid
- [ ] Valhalla tiles cover all station locations
- [ ] params.json date range is appropriate (30-90 days recommended)
- [ ] Timetable built successfully using test infrastructure
- [ ] Test queries return expected results
- [ ] Server runs with appropriate logging level
- [ ] Health check endpoint responds
- [ ] Monitoring/alerting configured
- [ ] Regular timetable rebuild scheduled (e.g., weekly)
- [ ] Backup strategy for timetable data
- [ ] Load testing completed

## Additional Resources

- **Solari GitHub**: https://github.com/headwaymaps/solari
- **GTFS Specification**: https://gtfs.org/
- **Valhalla Documentation**: https://valhalla.github.io/valhalla/
- **France Open Data**: https://transport.data.gouv.fr/
- **SNCF Open Data**: https://data.sncf.com/

## Getting Help

If you encounter issues:

1. Check this troubleshooting section
2. Verify your GTFS data with GTFS validators
3. Test with minimal data first (small date range)
4. Review server logs with debug logging enabled
5. Compare with working Seattle example in `tests/seattle/`

## Example: Complete Setup Script

```bash
#!/bin/bash
set -e

echo "=== Solari France TGV Setup ==="

# 1. Create directory structure
mkdir -p france_tgv/valhalla_tiles france_tgv/cases
cd france_tgv

# 2. Download GTFS (replace with your source)
echo "Downloading TGV GTFS data..."
# wget https://example.com/tgv_gtfs.zip -O sncf_tgv.zip

# 3. Create params.json
cat > params.json << 'EOF'
{
  "start_date": "2025-06-01",
  "num_days": 30
}
EOF

# 4. Download and build Valhalla tiles
echo "Building Valhalla tiles for France..."
wget https://download.geofabrik.de/europe/france-latest.osm.pbf
# Run valhalla_build_tiles (see Valhalla section above)

# 5. Build Solari
cd ..
echo "Building Solari..."
cargo build --release

# 6. Create test case
cat > france_tgv/cases/paris_lyon.json << 'EOF'
{
  "from_location": {"lat": 48.8445, "lon": 2.3737},
  "to_location": {"lat": 45.7608, "lon": 4.8590},
  "start_time": [2025, 152, 9, 0, 0, 0],
  "route": null
}
EOF

# 7. Build and test timetable
echo "Building timetable..."
./target/release/test_goldens --tests-dir france_tgv

# 8. Start server
echo "Starting server..."
./target/release/solari-server \
  --base-path france_tgv/output \
  --valhalla-tile-path france_tgv/valhalla_tiles \
  --port 8080
```

---

**Last Updated:** Based on Solari codebase analysis, January 2025

**Note:** This guide is based on the successful Seattle test setup. The same principles apply to any GTFS dataset, including France TGV.
