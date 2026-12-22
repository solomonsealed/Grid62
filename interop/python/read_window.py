"""Print the cells around a projected position in a Grid62 repository.

usage: python read_window.py REPOSITORY LAYER EPSG EASTING NORTHING [SNAPSHOT]
"""

import math
import sys

import icechunk
import numpy as np
import xarray as xr
import zarr


def read_window(store, layer, epsg, easting, northing, radius=2):
    """Return the native cells within `radius` rows and columns of a position.

    `store` belongs to a read-only Icechunk session, which pins one snapshot.
    `epsg` is a WGS 84 UTM or UPS code. The result has north at the top, cell
    centres in that CRS as `x` and `y`, and NaN for missing cells.
    """
    if 32601 <= epsg <= 32660:
        zone, false_northing = f"{epsg - 32600:02}", 0
    elif 32701 <= epsg <= 32760:
        # Both hemispheres share one array. Its northings are negative south of
        # the equator, where the southern CRS adds 10,000,000 m.
        zone, false_northing = f"{epsg - 32700:02}", 10_000_000
    elif epsg == 5041:
        zone, false_northing = "upsn", 0
    elif epsg == 5042:
        zone, false_northing = "upss", 0
    else:
        raise ValueError(f"EPSG:{epsg} is not a WGS 84 UTM or UPS code")

    info = zarr.open_group(store, path=f"layers/{layer}", mode="r")
    level = info.attrs["utm:layer"]["native"]
    # A one-metre UTM array has 14.7 million chunks. chunks=None stops Xarray
    # from planning a task for each of them where Dask is installed.
    group = f"{zone}/{layer}/{level}"
    array = xr.open_zarr(store, group=group, consolidated=False, chunks=None)[layer]

    size, _, west, _, _, north = array.attrs["spatial:transform"]
    north += false_northing
    row = math.floor((north - northing) / size)
    col = math.floor((easting - west) / size)
    if not (0 <= row < array.sizes["y"] and 0 <= col < array.sizes["x"]):
        raise ValueError(f"({easting}, {northing}) is outside the array of zone {zone}")

    top, left = max(row - radius, 0), max(col - radius, 0)
    window = array[top : row + radius + 1, left : col + radius + 1].load()
    rows, cols = (np.arange(length) for length in window.shape)
    window.attrs = {"units": array.attrs["units"], "proj:code": f"EPSG:{epsg}"}
    return window.assign_coords(
        y=north - (top + rows + 0.5) * size,
        x=west + (left + cols + 0.5) * size,
    )


if __name__ == "__main__":
    if len(sys.argv) not in (6, 7):
        sys.exit(__doc__.strip())
    path, layer, epsg, easting, northing, *snapshot = sys.argv[1:]
    repo = icechunk.Repository.open(icechunk.local_filesystem_storage(path))
    if snapshot:
        session = repo.readonly_session(snapshot_id=snapshot[0])
    else:
        session = repo.readonly_session("main")
    position = float(easting), float(northing)
    print(read_window(session.store, layer, int(epsg), *position).to_pandas())
