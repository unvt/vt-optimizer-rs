# Changelog

Purpose: Track user-visible changes in a concise, release-oriented format.

All notable changes to this project will be documented in this file.

The format is based on Keep a Changelog and adheres to Semantic Versioning.

## [Unreleased]

### Added
- Add `compare --content` to classify common tiles as `identical`, `same_decompressed`, or `different` by zoom and list up to `--topn` differing coordinates in text and JSON output.

### Changed
- `inspect` reads only the requested tile when the report shows nothing beyond its tile summary and the metadata, instead of scanning the whole archive. This covers the text output of `-z -x -y` and `--stats tile_summary`.

## [0.10.0] - 2027-01-01

### Fixed
- Reject overlong and overflowing varints in PMTiles directories and MLT layer prefixes instead of panicking or wrapping.
- Preserve valid uncompressed PMTiles directories beginning with the gzip signature.
- Stabilize MVT property order across repeated optimization.
- Support unsigned 64-bit layer statistics in SQLite and report counter overflow.
- Reject duplicate MBTiles output coordinates, preserve shared images in normalized copies and avoid creating missing source databases.
- Handle extreme and shadowed SQLite row IDs during pruning and stop workers on pipeline errors.
- Keep histogram bounds ordered for empty trailing buckets.

## [0.9.0] - 2026-12-27

### Added
- Filter `layer-stats` by layer, break down values by zoom and rank coordinates by metric differences with `--layers`, `--by-zoom-value` and `--top-tiles`.
- Limit distinct value groups with `--max-values` or aggregate them in temporary SQLite with `--spill-values`.

### Changed
- PMTiles MVT optimization streams tile data through a temporary file in the output directory and coalesces identical adjacent tiles. Allow extra disk space for the staged payloads.
- PMTiles layer scans flush batches at 256 entries or 16 MiB of stored data. Individual tiles exceeding 64 MiB stored or decompressed now fail with coordinate diagnostics.

## [0.8.0] - 2026-12-27

### Added
- Check PMTiles and MBTiles structure with `vt-optimizer verify`. Add `--deep` to decompress and decode vector tiles and report the failing XYZ coordinate.

### Changed
- Stage output files beside the destination and check them before publication. Reject input and output paths that refer to the same file, including hard links. Use a new path for MBTiles output.
- Reject unsupported `optimize --resume` and `--checkpoint` requests before starting a new job. Remove these flags to run from scratch.
- Reject MLT-to-MBTiles copies and MBTiles imports that mix gzip and uncompressed tile payloads.

### Fixed
- Flip the vertical coordinate between TMS and XYZ when converting between MBTiles and PMTiles. Regenerate conversions made with v0.7.0 or earlier from the original archive to correct north–south placement.
- Preserve metadata across conversions, including nested vector layer descriptions. Write a gzip-compressed PMTiles index and metadata, splitting large indexes into leaf directories.
- Match PMTiles v3 compression codes to the encoded bytes for uncompressed, gzip and Brotli output.
- Honor `--drop-empty-tiles` when optimizing MVT in PMTiles. Update zoom bounds and layer descriptions, preserve JSON types and remove stale tile statistics.
- Preserve all tile runs when copying PMTiles with leaf directories to MBTiles. Earlier versions could write a single incorrect row per leaf. Regenerate affected copies from the original PMTiles archive.

## [0.7.0] - 2026-12-26

### Added
- Group MVT and MLT features by layer, zoom and property value with `layer-stats`. Compare counts, parts, line lengths or polygon areas and dump individual tile layers.
- Use `--log debug` to see timing details for `inspect`, `compare` and `layer-stats`.

### Changed
- Speed up PMTiles inspection by aggregating directory entries across tile runs at each zoom.
- Process batches of tiles in parallel when decoding layers in `inspect`, `compare` and `layer-stats`.

## [0.6.0] - 2026-12-20

### Added
- Inspect, optimize and simplify MapLibre Tiles (MLT) in PMTiles v3. Optimization and simplification preserve MLT output.
- Compare two PMTiles archives with `vt-optimizer compare a.pmtiles b.pmtiles`. Report XYZ coverage, stored tile sizes and optional layer statistics across MVT and MLT.
- Use `--in-tile-only`, `--parts` and `--length` in `inspect` and `compare` to exclude buffer-only parts, count individual geometry parts and measure line lengths in 256-pixel tile units.
- Inspect individual MVT or MLT tiles in PMTiles with `--tile z/x/y --summary`.

### Changed
- Building from source requires Rust 1.98 or newer.

### Fixed
- Keep the original polygon ring when simplification would collapse it or reverse its winding.

## [0.5.0] - 2026-01-20

### Added
- Add before/after metrics to optimize reports (tile size, file size, features, vertices).

### Changed
- Add colored headings/labels and before/after deltas to optimize text summary.
- Inspect defaults: layer statistics are now opt-in via `--include-layer-list` to avoid expensive scans by default.

### Performance
- Inspect processing uses tile_column chunking for high zooms (z>=12).
- Histogram and zoom histogram scans now chunk by tile_column for high zooms (z>=12).

## [0.4.7] - 2026-01-18
### Added
- Add `--report-format` JSON/NDJSON output for optimize.
- Add Makefile targets for JSON report output from inspect/optimize.

### Changed
- Switch inspect output flag to `--report-format`.
- Require OUTPUT_MBTILES_PATH and STYLE_PATH for the optimize Makefile target.
- Move milestone history from SPEC into `docs/MILESTONE.md`.
- Drop p50/p95 from inspect stats in SPEC (not present in upstream vt-optimizer).
- Note future work for WAL disable option in compat mode and PMTiles v2 reads in SPEC.

## [0.4.6] - 2026-01-17
### Added
- Count tiles over `--max-tile-bytes` in inspect outputs for MBTiles/PMTiles.

## [0.4.5] - 2026-01-17
### Added
- Add `--unknown-filter` mode to control handling of unsupported style expressions during optimize.

### Changed
- Remove unsupported `--style-mode none` option.

## [0.4.4] - 2026-01-15
### Added
- Add tile size to tile summary output ("Size of tile").
- Add progress indicators for PMTiles inspect (spinner/bar depending on estimate availability).

### Changed
- Align PMTiles inspect output sections with MBTiles.
- Enforce Cargo.toml version bump for release PRs via CI.

## [0.4.3] - 2026-01-14
### Added
- Add a "Top 10 big tiles" section to inspect text output (respects --zoom).
- Allow `inspect -z/-x/-y` to show tile summaries in compat-style arguments.
- Document an inspect workflow and tips in HOW_TO.

### Changed
- Hide Metadata/Summary/Histogram/Layers output when `-x/-y` are provided.
- Skip "Top 10 big tiles" output when `-x/-y` are provided.

## [0.4.2] - 2026-01-14
### Changed
- Improve inspect text output readability (summary list items, zoom table with percentages).
- Hide histogram-by-zoom section by default and add zoom-level tip to the Zoom section.

## [0.4.1] - 2026-01-14
### Changed
- Bump rusqlite to 0.38 (bundled) and adjust SQLite row reads for u64 conversions.

## [0.4.0] - 2026-01-14
### Changed
- Change edition to 2024 in Cargo.toml

## [0.3.2] - 2026-01-14
### Changed
- Limit compat z/x/y inspection output to tile summary only.
- Add label coloring for tile summary entries (including layer/keys lines).

## [0.3.1] - 2026-01-14
### Changed
- Improve inspect text output readability (colored labels, title styling, path underline).
- Show layer/feature/key/value totals in summary output.
- Add a visible gap between progress output and report text.

## [0.3.0] - 2026-01-13

### Added
- parallel MBTiles prune with multi-reader pipeline.
- prune options for SQLite read/write cache sizing and dropping empty tiles.

### Changed
- fallback to zoom-based reader partitioning when rowid is unavailable.

## [0.1.5] - 2026-01-13

### Added
- inspect `--layers` filter for file layers and tile summaries.

## [0.1.4] - 2026-01-13

### Changed
- Allow `inspect --stats` without value to show possible values.

## [0.1.3] - 2026-01-13

### Changed
- Require `make fmt` and `make clippy` before every commit (AGENTS update).

## [0.1.2] - 2026-01-13

### Added
- Tile summary per-layer vertex/value counts.

## [0.1.1] - 2026-01-13

### Added
- Tile summary totals.

## [0.1.0] - 2026-01-08

### Changed
- Removed aarch64-unknown-linux-gnu target from release workflow.
