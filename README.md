# vt-optimizer-rs

A Rust CLI for inspecting, comparing, and optimizing vector tiles.
Use [`inspect`](#inspect), [`compare`](#compare), [`layer-stats`](#layer-stats), [`optimize`](#optimize) and [`simplify`](#simplify) with PMTiles v3 archives
containing **Mapbox Vector Tiles (MVT)** or **MapLibre Tiles (MLT)**.
You can also inspect and optimize MVT in MBTiles.

This project is inspired by and aims to be compatible with ibesora's vt-optimizer. See the original project for reference: https://github.com/ibesora/vt-optimizer

The CLI supports Mapbox and MapLibre style filters, a legacy interface, and a `vt-compat` mode for vt-optimizer layer visibility behavior.
See [docs/HOW_TO.md](docs/HOW_TO.md).

## Features

- Inspect MBTiles and PMTiles with histograms, layer statistics, and summaries
- Automatically detect MLT in PMTiles v3 and inspect individual XYZ tiles
- Compare two PMTiles archives with `vt-optimizer compare a.pmtiles b.pmtiles` to find missing tiles and size changes
- Use `compare --include-layer-list` to compare feature and vertex counts by layer
- Optimize (prune) tiles using style visibility and filters
- Simplify a target tile by z/x/y with optional tolerance
- PMTiles input/output for optimize
- MBTiles `map/images` schema support
- `vt-compat` mode for vt-optimizer parity (filter ignored)

## Install

Download a prebuilt binary from GitHub Releases and put it on your PATH:

- Get the latest release artifact from [Releases](https://github.com/yuiseki/vt-optimizer-rs/releases).
- Extract the archive and move `vt-optimizer` (or `vt-optimizer.exe`) into a directory on your PATH.

Or build from source with Rust 1.98 or newer and `protoc`:

```bash
cargo build --release
```

## Quickstart

```bash
# build
cargo build --release

# inspect a tileset
./target/release/vt-optimizer inspect /path/to/tiles.mbtiles

# inspect MLT layers in a PMTiles archive
./target/release/vt-optimizer inspect kanto-mlt.pmtiles --include-layer-list

# compare two builds of the same area
./target/release/vt-optimizer compare a.pmtiles b.pmtiles
```

## Usage

This project ships a `vt-optimizer` CLI. It supports both the modern subcommands and a vt-optimizer compatible legacy interface (no subcommand).

If you want vt-optimizer-style usage, see the Legacy section first.

### Verify

Run `vt-optimizer verify archive.pmtiles` or `vt-optimizer verify archive.mbtiles`
to check the archive structure read-only. Errors return a nonzero exit status.
Add `--deep` to decode MVT or MLT payloads and report failing XYZ coordinates.
A shared PMTiles run is decoded once. The default checks structure only.

### Inspect

PMTiles v3 archives with MapLibre Tiles (MLT, tile type 6, layer tag 0x01)
are detected automatically. Use `--include-layer-list` to decode selected
tiles and aggregate feature, vertex and distinct property counts. Use
`--tile z/x/y --summary` for a single XYZ tile. MLT is supported in
PMTiles only.

On large archives, use `-z -x -y`, or add `--stats tile_summary`, to read only
that tile. Other reports include archive-wide statistics and scan every entry.

```bash
vt-optimizer inspect kanto-mlt.pmtiles --include-layer-list
vt-optimizer inspect asakusa-mlt.pmtiles --tile 14/14554/6449 --summary --layers buildings --report-format json
```

```bash
# basic summary
vt-optimizer inspect /path/to/tiles.mbtiles

# PMTiles
vt-optimizer inspect /path/to/tiles.pmtiles

# JSON output
vt-optimizer inspect /path/to/tiles.mbtiles --report-format json

# NDJSON output
vt-optimizer inspect /path/to/tiles.mbtiles --report-format ndjson
```

### Compare

The `compare` subcommand accepts two PMTiles v3 archives. Each can use MVT
or MLT, so you can compare different encodings or two tile generators.

```bash
vt-optimizer compare a.pmtiles b.pmtiles
vt-optimizer compare a.pmtiles b.pmtiles --zoom 14 --topn 5
vt-optimizer compare a.pmtiles b.pmtiles --tile 14/14554/6449
vt-optimizer compare a.pmtiles b.pmtiles --include-layer-list --report-format json

# compare Cosmotiler against a Planetiler baseline
vt-optimizer compare tokyo-planetiler-shortbread-mlt.pmtiles \
  tokyo-cosmotiler-shortbread.pmtiles --include-layer-list
```

Use the first archive as the baseline. Positive deltas mean B is larger.
The default comparison reads PMTiles v3 directories and reports XYZ coverage
by zoom, examples unique to each side, and the largest absolute changes in
stored size at shared coordinates. `--topn` limits each list (default 10).
The file sizes include headers and indexes. The zoom totals count stored
payload bytes once per XYZ, including references to shared data.

`--include-layer-list` decodes selected MVT or MLT tiles and compares feature
and vertex counts by layer, including coordinates unique to one side.
`--tile` enables this automatically. Matching sizes or counts do not establish
geometry or attribute equality. Differences are reported with exit status 0.
Read and decode errors return a nonzero status.

### Compare layer content across tile generators

Two generators can encode the same roads as different numbers of features.
They can also copy points into neighbouring tile buffers. Use the same zoom
and extract when comparing generators.

```bash
vt-optimizer inspect kanto.pmtiles --zoom 14 --in-tile-only --parts
vt-optimizer compare a.pmtiles b.pmtiles --zoom 12 --in-tile-only --parts --length
```

Each flag enables `--include-layer-list` for `inspect` and `compare`.
Without these flags the original counts include buffers.

| Option | Effect on layer statistics |
| --- | --- |
| `--in-tile-only` | Count a point if both coordinates are in `[0, extent)`. A line or polygon part must have a bounding box overlapping the tile interior on both axes. Polygon bounds use the exterior ring. |
| `--parts` | Add the number of individual points, lines and polygons. A polygon with holes counts once. |
| `--length` | Add line length in pixels on a 256-pixel tile, using each layer's extent. Polygon perimeters are excluded. |

A feature contributes once if any part qualifies. Only qualifying parts
contribute vertices. With `--in-tile-only`, a line segment contributes its
full length if its midpoint is in the tile. This estimates length without
clipping. Fractional pixels are retained through aggregation.

JSON adds `part_count` and `line_length_px` to `inspect` rows in `file_layers`
when requested. In `compare`, look for `parts_a`, `parts_b`,
`line_length_px_a` and `line_length_px_b` under `layers`. The options affect
layer statistics only. Tile coverage and stored byte counts stay unchanged.

### Layer stats

Use `layer-stats` to find which zooms or classes account for differences
between two tile generators. It accepts one or two PMTiles v3 archives
(MVT or MLT) and streams tile runs in directory order. With two inputs,
the table shows A, B and A/B. A dash means B is zero.

```bash
vt-optimizer layer-stats a.pmtiles --keys name --max-values 100000
vt-optimizer layer-stats a.pmtiles b.pmtiles --keys name --spill-values --report-format json
vt-optimizer layer-stats a.pmtiles b.pmtiles --parts --top-tiles 10
vt-optimizer layer-stats a.pmtiles --keys class,subclass
vt-optimizer layer-stats a.pmtiles b.pmtiles --layers streets,buildings --zoom 12 --keys kind --parts
vt-optimizer layer-stats a.pmtiles b.pmtiles --length --report-format json
vt-optimizer layer-stats a.pmtiles b.pmtiles --area
vt-optimizer layer-stats a.pmtiles b.pmtiles --by-zoom-value --keys kind --report-format json
vt-optimizer layer-stats a.pmtiles b.pmtiles --dump 14/14554/6449/buildings --keys kind,height
```

Each layer has a total, one row per zoom and one row per selected
`key=value` across the selected zooms. Keys are independent, so one feature
can contribute to several rows. Run `layer-stats --help` for the default keys.
Use low-cardinality keys for large archives since each distinct value takes memory.

Like [Cosmotiler's layer_stats](https://github.com/yuiseki/cosmotiler/blob/main/examples/layer_stats.rs),
the default counts features using the in-tile test above. Use `--with-buffer`
to include the full stored geometry. Select at most one alternative measure.

- `--parts` counts individual points, lines and polygons.
- `--length` sums line lengths in pixels. Segment midpoints are truncated
  toward zero in tile coordinates before testing membership.
- `--area` sums polygon areas in square pixels, clipping rings to the tile
  unless buffers are included and subtracting holes.

Both measurements use a 256-pixel tile and round per feature.
`--dump` lists selected attributes and each part's point count, length
and endpoints normalized to extent 4096. It includes buffers and uses
exterior rings for polygons.

JSON reports map layer names to `total`, `by_zoom` and `by_value`. Each
measurement is an `[A, B]` pair with zero for an absent input or row.
Dump JSON contains two feature arrays in input order.

### Find the tile with the largest difference

Compare two archives with the same layer names. This example selects roads,
ranks coordinates by part count and uses `jq` to inspect the first result.

```sh
a=cosmotiler.pmtiles
b=planetiler.pmtiles
vt-optimizer layer-stats "$a" "$b" --zoom 12 --layers streets --keys kind \
  --parts --by-zoom-value --top-tiles 10 --report-format json > streets.json

tile=$(jq -r '.streets.top_tiles.common[0] | select(. != null) | .xyz + "/" + .layer' streets.json)
if [ -n "$tile" ]; then
  vt-optimizer layer-stats "$a" "$b" --dump "$tile" --keys kind
fi
```

- `by_zoom_value["12"]["kind"]` maps each value to its `[A, B]` counts.
  The key and value stay separate even when either contains `=`.
- `top_tiles` has three lists per layer. `common` includes shared coordinates
  with unequal measurements. `only_a` and `only_b` list missing coordinates
  on the other side. Each list holds up to N rows ordered by absolute
  difference, then ascending PMTiles tile ID.
- `delta` is B minus A. A missing tile is `null` and contributes zero to
  the difference. A present tile without the selected layer measures zero.
  The text summary retains its A/B ratio.
- The ranked scan reads runs in order. The dump includes buffered geometry,
  so its part count can differ from the default in-tile count.

For high-cardinality keys such as names, use `--max-values N` to stop if
any layer exceeds N distinct `key=value` groups across both inputs.
Use `--spill-values` to stream exact counts via temporary SQLite when
the full value table would consume too much memory. This trades disk space
and processing time for lower memory use on large value sets. Choose one
of these modes. Both are optional.

### Optimize

Checkpointing is not available yet. Passing `--checkpoint` or `--resume`
returns an error before any files are opened. Earlier versions silently
started a new optimization.

For MLT input, `optimize` writes MLT back to PMTiles v3. The default
`layer+filter` mode evaluates style visibility and feature filters at each
zoom. Intact layers keep their original encoded bytes. Only layers with
a subset of features remaining are re-encoded. Use `--style-mode layer`
to apply visibility rules alone, or `--drop-empty-tiles` to omit empty
coordinates. Supported MLT compression modes are none, gzip and Brotli.

For example, save this style as `roads.json` to select primary roads in
Shortbread tiles. The example drops features with an unknown filter result,
including those missing `kind`.

```json
{
  "version": 8,
  "sources": {"osm": {"type": "vector", "tiles": ["https://example.org/{z}/{x}/{y}.mlt"]}},
  "layers": [{
    "id": "primary", "type": "line", "source": "osm", "source-layer": "streets",
    "filter": ["==", ["get", "kind"], "primary"]
  }]
}
```

```bash
vt-optimizer optimize tokyo-mlt.pmtiles --style roads.json --unknown-filter drop --output roads.pmtiles
vt-optimizer compare tokyo-mlt.pmtiles roads.pmtiles --include-layer-list
```

```bash
# style-based pruning (layer+filter)
vt-optimizer optimize /path/to/tiles.mbtiles \
  --output /path/to/tiles.optimized.mbtiles \
  --style /path/to/style.json

# tune parallel IO + memory and drop empty tiles
vt-optimizer optimize /path/to/tiles.mbtiles \
  --output /path/to/tiles.optimized.mbtiles \
  --style /path/to/style.json \
  --threads 16 \
  --readers 8 \
  --io-batch 2000 \
  --read-cache-mb 2048 \
  --write-cache-mb 4096 \
  --drop-empty-tiles

# vt-optimizer compatible mode (visibility only)
vt-optimizer optimize /path/to/tiles.mbtiles \
  --output /path/to/tiles.optimized.mbtiles \
  --style /path/to/style.json \
  --style-mode vt-compat

# PMTiles optimize
vt-optimizer optimize /path/to/tiles.pmtiles \
  --output /path/to/tiles.optimized.pmtiles \
  --style /path/to/style.json
```

### Copy

When converting between MBTiles and PMTiles, `copy` flips the vertical coordinate
between TMS and XYZ. Regenerate conversions made with v0.7.0 or earlier
from the original archive to correct north–south placement.

```bash
vt-optimizer copy /path/to/tiles.mbtiles --output /path/to/tiles.copy.mbtiles
```

### Simplify

Extract one XYZ tile into a new archive. For MLT in PMTiles v3, the output
remains MLT with the original compression, feature IDs, properties and
layer extents. Repeat `--layer` to select several layers or omit it to
keep all layers. A positive `--tolerance` simplifies lines and polygon rings
in tile coordinate units. Omit it to extract without simplifying.

```bash
vt-optimizer simplify tokyo-cosmotiler-shortbread.pmtiles \
  --z 14 --x 14554 --y 6449 --layer streets --tolerance 1 \
  --output streets.pmtiles
vt-optimizer compare tokyo-cosmotiler-shortbread.pmtiles streets.pmtiles \
  --tile 14/14554/6449
```

The command reports feature and vertex counts. Fewer vertices can still
produce a larger compressed tile. Shared boundaries are simplified
independently, so check for gaps or overlaps before using the result.

```bash
# MBTiles: simplify a single tile (z/x/y) with tolerance
vt-optimizer simplify /path/to/tiles.mbtiles --z 10 --x 908 --y 396 --tolerance 0.5

# PMTiles: simplify a single tile (z/x/y)
vt-optimizer simplify /path/to/tiles.pmtiles --z 10 --x 908 --y 396 --tolerance 0.5
```

### Legacy (vt-optimizer compatible)

```bash
# optimize (no subcommand)
vt-optimizer -m /path/to/tiles.mbtiles \
  -s /path/to/style.json \
  -o /path/to/tiles.optimized.mbtiles

# inspect a tile summary
vt-optimizer -m /path/to/tiles.mbtiles -z 10 -x 908 -y 396
```

## Style modes

- `layer+filter` (default): keeps features matching supported filter expressions
- `layer`: keeps entire layers that are visible (no filter evaluation)
- `vt-compat`: same as vt-optimizer visibility behavior (min/max zoom, layout visibility, paint non-zero), filter ignored

## Notes

- Unknown filter expressions are treated as **keep** and are reported in the optimize summary.
- MBTiles with `map/images` schema are supported for inspect/copy/optimize.
- PMTiles optimize currently rewrites the archive with preserved metadata and compression.
- simplify outputs a single-tile MBTiles/PMTiles and reports feature/vertex counts in stdout.

## Development

```bash
cargo test
```

## Release flow

See [docs/RELEASE.md](docs/RELEASE.md) for the main → release process and tagging rules.

## DPG context

vt-optimizer-rs is intended for public-interest geospatial workflows, including UNVT use cases. The project follows Digital Public Goods (DPG) guidelines and provides documentation to support transparent ownership, privacy, and safe use.

## DPG documentation links

- [docs/DPG.md](docs/DPG.md)
- [GOVERNANCE.md](GOVERNANCE.md)
- [MAINTAINERS.md](MAINTAINERS.md)
- [SECURITY.md](SECURITY.md)
- [SUPPORT.md](SUPPORT.md)
- [PRIVACY.md](PRIVACY.md)
- [DO_NO_HARM.md](DO_NO_HARM.md)
- [docs/DATA_EXPORT.md](docs/DATA_EXPORT.md)
