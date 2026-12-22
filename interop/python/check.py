"""Compare read_window with the values fixture.rs recorded in a directory.

usage: python check.py DIRECTORY
"""

import json
import pathlib
import sys

import icechunk
import numpy as np

from read_window import read_window

directory = pathlib.Path(sys.argv[1])
cases = json.loads((directory / "expected.json").read_text())
storage = icechunk.local_filesystem_storage(str(directory / "icechunk"))
repo = icechunk.Repository.open(storage)
for case in cases:
    store = repo.readonly_session(snapshot_id=case["snapshot"]).store
    window = read_window(store, case["layer"], case["epsg"], *case["position"])
    np.testing.assert_array_equal(window.x, case["x"])
    np.testing.assert_array_equal(window.y, case["y"])
    # The conversion turns null into NaN, which only equals another NaN here.
    np.testing.assert_array_equal(window, np.array(case["values"], dtype=float))

store = repo.readonly_session("main").store
for epsg, easting, northing in [
    (32610, 99_999, 0),
    (32756, 500_000, 999_999),
    (4326, 12, 55),
]:
    try:
        read_window(store, "height", epsg, easting, northing)
    except ValueError as error:
        print(f"Refused: {error}")
    else:
        sys.exit(f"read a window at ({easting}, {northing}) in EPSG:{epsg}")
print(f"{len(cases)} windows match the values read by Grid62")
