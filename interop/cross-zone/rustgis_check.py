"""Compare what RustGIS and Grid62 read from a survey across 12°E.

usage: python rustgis_check.py DIRECTORY GRID62

fixture.rs writes DIRECTORY, which serves one run. GRID62 is the command line
tool. This also runs the server of icechunk-go, so it needs Go. It opens no
window. It leaves a map and two pictures in DIRECTORY to check by eye.
"""

import contextlib
import json
import pathlib
import socket
import subprocess
import sys
import time

import rustgis

if len(sys.argv) != 3:
    sys.exit(__doc__.strip())
directory, grid62 = pathlib.Path(sys.argv[1]).resolve(), sys.argv[2]
here = pathlib.Path(__file__).resolve().parent
survey = json.loads((directory / "expected.json").read_text())
layer, centres, snapshots = survey["layer"], survey["centres"], survey["snapshots"]
repository, report = directory / "icechunk", directory / "report"
# The site in the metres of each zone: west, south, east and north.
site = {32: [833820, 100, 834140, 300], 33: [165860, 100, 166180, 300]}
# Each output centre belongs to one UTM zone. Zone 31 starts at Greenwich.
primary = [31 + int(lon // 6) for lon, _ in centres]


def run(*command):
    """Run a program and return what it prints."""
    return subprocess.run(command, check=True, stdout=subprocess.PIPE).stdout


@contextlib.contextmanager
def serve():
    """Serve the repository to this computer only, read-only and on a new port."""
    with socket.socket() as unused:
        unused.bind(("127.0.0.1", 0))
        host, port = unused.getsockname()
    command = directory / "icechunk-go", "serve", "-addr", f"{host}:{port}", repository
    server = subprocess.Popen(command)
    try:
        while server.poll() is None:
            with contextlib.suppress(ConnectionRefusedError):
                socket.create_connection((host, port)).close()
                break
            time.sleep(0.05)
        yield f"http://{host}:{port}/zarr"
    finally:
        server.terminate()
        server.wait()


def window(url, version, zone):
    """Name the site in one snapshot and zone the way RustGIS expects it."""
    return {
        "url": f"{url}/{snapshots[version]['id']}",
        "variable": f"{zone}/{layer}/{survey['native']}/{layer}",
        "bbox": site[zone],
    }


def check_place(session, name, zone):
    """Stop unless RustGIS puts a layer of 10 m cells exactly on the site."""
    info = session.run("raster.info", layer=name)
    extent = [info["extentInCrs"][side] for side in ("xmin", "ymin", "xmax", "ymax")]
    place = [info["crs"], info["cellSize"], extent]
    if place != [f"EPSG:326{zone}", [10, 10], site[zone]]:
        sys.exit(f"{name} is not on the site: {place}")


def open_surveys(session, url):
    """Read every snapshot in both zones from the server, as one layer each."""
    for version in snapshots:
        for zone in site:
            name, source = f"{version} {zone}", window(url, version, zone)
            [array] = session.run("raster.zarrInfo", source)["variables"]
            if array["units"] != survey["units"]:
                sys.exit(f"{name} holds units {array['units']}")
            session.run("layer.addZarr", source, name=name)
            check_place(session, name, zone)


def sample(session, name):
    """Return the value of a layer at each output centre, or None in a gap."""
    found = session.run("raster.spectral", layer=name, points=centres)
    return [profile["values"][0] for profile in found["profiles"]]


def heights(session, version, zones=primary):
    """Return the height at each output centre, taken from the given zones."""
    copies = {zone: sample(session, f"{version} {zone}") for zone in site}
    return [copies[zone][cell] for cell, zone in enumerate(zones)]


def compare(source, found, expected):
    """Stop if any cells differ. Only a gap equals a gap."""
    wrong = [cell for cell in range(len(centres)) if found[cell] != expected[cell]]
    for cell in wrong[:5]:
        row, col = divmod(cell, survey["grid"]["shape"][1])
        values = f"RustGIS {found[cell]}, expected {expected[cell]}"
        print(f"{source}, row {row}, column {col}: {values}", file=sys.stderr)
    if wrong:
        sys.exit(f"{source}: {len(wrong)} cells differ")


def check_surveys(session, when):
    """Compare the surveys with the heights Grid62 reads."""
    for version, saved in snapshots.items():
        source = f"{when}, {version} {saved['id']}"
        compare(source, heights(session, version), saved["heights"])


def check_report(session, when):
    """Compare the rasters of the report with the surveys, and return both."""
    pairs = list(zip(heights(session, "before"), heights(session, "after")))
    change = [None if None in pair else pair[1] - pair[0] for pair in pairs]
    coverage = [(old is None) + 2 * (new is None) for old, new in pairs]
    compare(f"{when}, change.tif", sample(session, "change"), change)
    compare(f"{when}, coverage.tif", sample(session, "coverage"), coverage)
    return change, coverage


# go.mod sets the version of the server.
server = "github.com/solomonsealed/icechunk-go/cmd/icechunk-go"
run("go", "build", "-C", here, "-o", directory / "icechunk-go", server)
# --qgis adds a style for each raster, which RustGIS applies.
request = here.parents[1] / "cli/demo/grid.json"
pair = snapshots["before"]["id"], snapshots["after"]["id"]
run(grid62, "compare", repository, layer, *pair, request, report, "--qgis")

gis = rustgis.Session()
with serve() as url:
    open_surveys(gis, url)
for name in "coverage", "change":
    gis.add_data(report / f"{name}.tif", name)
    check_place(gis, name, 32)
check_surveys(gis, "first read")
# The control has all its heights in the other zone, where no reader may look.
copies = heights(gis, "control", [65 - zone for zone in primary])
compare("control, other zone", copies, snapshots["after"]["heights"])
change, coverage = check_report(gis, "first read")

volume = json.loads((report / "volume.json").read_text())
# The report has to follow the request and the 10 m cells that check_place found.
area, chosen = 10 * 10, json.loads(request.read_text())["threshold"]["metres"]
for name, threshold in ("raw", 0), ("selected", chosen):
    large = [rise for rise in change if rise is not None and abs(rise) > threshold]
    for key, expected in {
        "cell_area_m2": area,
        "threshold_m": threshold,
        "measured_area_m2": area * coverage.count(0),
        "changed_area_m2": area * len(large),
        "fill_m3": area * sum(rise for rise in large if rise > 0),
        "cut_m3": -area * sum(rise for rise in large if rise < 0),
        "net_m3": area * sum(large),
    }.items():
        if volume[name][key] != expected:
            sys.exit(f"{name} {key}: report {volume[name][key]}, expected {expected}")

# Show the report and the edge of the zones. Keep the surveys as hidden layers.
edge = {"type": "LineString", "coordinates": [[12, 0.0008], [12, 0.0028]]}
gis.add_geojson(edge, "12°E")
surveys = [f"{version} {zone}" for version in snapshots for zone in site]
gis.run("layer.visibility", layer=surveys, visible=False)
gis.zoom_to("change")
gis.save(directory / "map.rgis")

# Save other heights in the same cells. The snapshots have to stay as they are.
edit = report / "change.tif", "--expect", snapshots["control"]["id"]
later = json.loads(run(grid62, "import", repository, layer, *edit))["snapshot"]

# The map holds copies of the surveys, so it opens without the server.
reopened = rustgis.Session()
reopened.open(directory / "map.rgis")
check_surveys(reopened, "map.rgis")
check_report(reopened, "map.rgis")
for shown, hidden in ("change", "coverage"), ("coverage", "change"):
    reopened.run("layer.visibility", layer=shown, visible=True)
    reopened.run("layer.visibility", layer=hidden, visible=False)
    reopened.to_png(directory / f"{shown}.png", width=960, height=640)

# A copy must not pass for a new read.
try:
    rustgis.Session().run("layer.addZarr", window(url, "before", 32))
except rustgis.RustGISError as error:
    if error.code != "error.network-unreachable":
        raise
else:
    sys.exit("RustGIS read a snapshot without the server")
# The import saved the values of change.tif as heights.
snapshots["later"] = {"id": later, "heights": change}
gis = rustgis.Session()
with serve() as url:
    open_surveys(gis, url)
check_surveys(gis, "second read")

print(f"RustGIS {rustgis.__version__} and Grid62 read the same {len(centres)} cells")
print(f"Now check map.rgis, change.png and coverage.png by eye, in {directory}")
