"""Compare what Grid62, Go and Python read from a survey across 12°E.

usage: python check.py DIRECTORY GRID62

fixture.rs writes DIRECTORY, which serves one run. GRID62 is the command line
tool. This also runs main.go, so it needs Go.
"""

import json
import pathlib
import subprocess
import sys

import icechunk
import numpy as np
import pyproj
import tifffile
import zarr

if len(sys.argv) != 3:
    sys.exit(__doc__.strip())
directory, grid62 = pathlib.Path(sys.argv[1]).resolve(), sys.argv[2]
here = pathlib.Path(__file__).resolve().parent
survey = json.loads((directory / "expected.json").read_text())
layer, grid, snapshots = survey["layer"], survey["grid"], survey["snapshots"]
storage = icechunk.local_filesystem_storage(str(directory / "icechunk"))
problems = []

# Each output centre belongs to one UTM zone. Zone 31 starts at Greenwich.
row, col = np.indices(grid["shape"]) + 0.5
a, b, c, d, e, f = grid["transform"]
to_degrees = pyproj.Transformer.from_crs(grid["epsg"], 4326, always_xy=True)
lon, lat = to_degrees.transform(a * col + b * row + c, d * col + e * row + f)
primary = 31 + np.floor(lon / 6).astype(int)


def read(version, zones):
    """Return the native cell around each output centre, from the given zones."""
    # Open the repository again, so that no cache can answer for the snapshot.
    repo = icechunk.Repository.open(storage)
    store = repo.readonly_session(snapshot_id=snapshots[version]["id"]).store
    heights = np.empty(grid["shape"], np.float32)
    for zone in np.unique(zones):
        path = f"{zone:02}/{layer}/{survey['native']}/{layer}"
        array = zarr.open_array(store, path=path, mode="r")
        if array.attrs["units"] != survey["units"]:
            sys.exit(f"{path} holds units {array.attrs['units']}")
        crs = array.attrs["proj:code"]
        to_metres = pyproj.Transformer.from_crs(4326, crs, always_xy=True)
        dx, _, west, _, dy, north = array.attrs["spatial:transform"]
        cells = zones == zone
        x, y = to_metres.transform(lon[cells], lat[cells])
        rows, cols = np.floor((y - north) / dy), np.floor((x - west) / dx)
        heights[cells] = array.vindex[rows.astype(int), cols.astype(int)]
    return heights


def run(*command):
    """Run a program and return the JSON it prints."""
    done = subprocess.run(command, check=True, stdout=subprocess.PIPE)
    return json.loads(done.stdout)


def raster(path):
    """Read a raster of the command line tool, which has to match the grid."""
    with tifffile.TiffFile(path) as tiff:
        tags = tiff.geotiff_metadata
        crs, corner = tags["ProjectedCSTypeGeoKey"], tags["ModelTiepoint"]
        place = [crs, tags["ModelPixelScale"], corner]
        if place != [grid["epsg"], [a, -e, 0], [0, 0, 0, c, f, 0]]:
            sys.exit(f"{path} is not on the grid: {place}")
        return tiff.asarray()


def compare(source, reader, found, other, expected):
    """Note the cells that differ. Only a missing height equals a missing one."""
    found = np.array(found, np.float32).reshape(primary.shape)
    expected = np.array(expected, np.float32).reshape(primary.shape)
    different = (found != expected) & ~(np.isnan(found) & np.isnan(expected))
    for row, col in np.argwhere(different)[:5]:
        values = f"{reader} {found[row, col]}, {other} {expected[row, col]}"
        problems.append(f"{source}, row {row}, column {col}: {values}")
    if different.sum() > 5:
        problems.append(f"{source}: {different.sum()} cells differ")


def report_problems():
    if problems:
        sys.exit("\n".join(problems))


def check(name):
    """Read every snapshot with every reader, then check the rasters and totals."""
    go = run("go", "run", "-C", here, ".", directory)
    python = {version: read(version, primary) for version in snapshots}
    for version, saved in snapshots.items():
        source = f"{version} {saved['id']}"
        compare(source, "Go", go[version], "Grid62", saved["heights"])
        compare(source, "Python", python[version], "Grid62", saved["heights"])
    # The control has all its heights in the other zone, where no reader may look.
    missing, copies = np.full(primary.shape, np.nan), read("control", 65 - primary)
    compare("control", "Grid62", snapshots["control"]["heights"], "expected", missing)
    compare("control", "other zone", copies, "expected", python["after"])
    report_problems()

    change = python["after"].astype(float) - python["before"]
    coverage = np.isnan(python["before"]) + 2 * np.isnan(python["after"])
    request, report = here.parents[1] / "cli/demo/grid.json", directory / name
    pair = snapshots["before"]["id"], snapshots["after"]["id"]
    run(grid62, "compare", directory / "icechunk", layer, *pair, request, report)
    for file, expected in [("change.tif", change), ("coverage.tif", coverage)]:
        compare(f"{name}/{file}", "CLI", raster(report / file), "Python", expected)
    # The control has no height in a primary zone, so the tool has to refuse it.
    pair = snapshots["after"]["id"], snapshots["control"]["id"]
    report = directory / "control"
    command = grid62, "compare", directory / "icechunk", layer, *pair, request, report
    error = subprocess.run(command, capture_output=True, text=True).stderr
    if "no shared measurements" not in error:
        problems.append(f"{name}: grid62 compare did not refuse the control: {error!r}")

    area = abs(a * e - b * d)
    pairs = change[coverage == 0]
    large = pairs[abs(pairs) > 0.5]
    for label, found, expected in [
        ("centres in zone 32", np.sum(primary == 32), 320),
        ("centres in zone 33", np.sum(primary == 33), 320),
        ("pairs", pairs.size, 591),
        ("rises", np.sum(pairs > 0), 95),
        ("falls", np.sum(pairs < 0), 61),
        ("unchanged", np.sum(pairs == 0), 435),
        ("new", np.sum(coverage == 1), 21),
        ("lost", np.sum(coverage == 2), 15),
        ("missing in both", np.sum(coverage == 3), 13),
        ("fill in m³", area * pairs[pairs > 0].sum(), 11_300),
        ("cut in m³", -area * pairs[pairs < 0].sum(), 6_300),
        ("net in m³", area * pairs.sum(), 5_000),
        ("pairs above 0.5 m", large.size, 104),
        ("net above 0.5 m in m³", area * large.sum(), 4_600),
    ]:
        if found != expected:
            problems.append(f"{label}: {found}, expected {expected}")
    report_problems()
    print(f"{name}: Grid62, Go and Python read the same {primary.size} cells")


check("first")
# Save other heights in the same cells. The snapshots have to stay as they are.
control = snapshots["control"]["id"]
change = directory / "first/change.tif"
run(grid62, "import", directory / "icechunk", layer, change, "--expect", control)
if icechunk.Repository.open(storage).lookup_branch("main") == control:
    sys.exit("The import saved nothing")
check("again")
