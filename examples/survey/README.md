# A Sierra Nevada survey in two zones

The meridian at 120°W runs down the middle of this sample. Grid62 stores
the western and eastern halves in UTM zones 10 and 11 with a 5 km overlap.
The example uses one Icechunk commit for the import and a single snapshot
for the mosaic.

## Run the example

From the root of the repository, download a small public elevation model
and give the example a new output directory. No API key is needed.

```sh
work=$(mktemp -d)
curl -fLsS 'https://elevation.nationalmap.gov/arcgis/rest/services/3DEPElevation/ImageServer/exportImage?bbox=-120.30,38.50,-119.70,38.80&bboxSR=4326&imageSR=4326&size=900,450&adjustAspectRatio=false&format=tiff&pixelType=F32&interpolation=RSP_BilinearInterpolation&f=image' \
  -o "$work/sierra.tif"
cargo run --locked --features geotiff --example survey -- \
  "$work/sierra.tif" "$work/result"
echo "$work/result"
```

The output directory contains a local Icechunk repository in `icechunk/`
and a north-up image in `relief.ppm`. The [renderer](hillshade.rs) uses
the slope in metres along each axis and light from the northwest at 45°.
The README preview is a JPEG of that image. Blue marks lower terrain,
cream marks higher peaks and dark navy marks missing cells.

## What to check

The [example](main.rs) reads a 900 × 450 pixel GeoTIFF and samples it into
50 m cells. It checks two projected cell centres against the source, builds
mean overviews, and raises one zone 10 cell by 0.5 m. This last edit is
synthetic. Both snapshot IDs are printed so you can revisit the original
survey after the correction.

| UTM zone | Grid62 row, column | Easting, northing (m) | Source row, column | Original (m) | Edited (m) |
| --- | --- | --- | --- | ---: | ---: |
| 10 | 102367, 12873 | 743675, 4281625 | 225, 150 | 2073.248 | 2073.748 |
| 11 | 102367, 3127 | 256375, 4281625 | 225, 750 | 2057.375 | 2057.375 |

Indices start at zero. These reference values come from the export below.
PROJ supplied the geographic centres independently. The original 100 m
parent of the edited cell averaged 2069.307 m. Rebuild the overviews again
to include the correction.

For the reference run, we copied each array's `zarr.json` and the encoded
chunk containing the control point out of both Icechunk snapshots without
decoding them. GDAL 3.12.2 read those Zarr v3 arrays and the source GeoTIFF
independently. Both original heights matched the source exactly. Only the
western control point changed, and an unwritten cell read as NaN in both
arrays. This check used sparse Zarr exports. The Rust example handled direct
access to the Icechunk repository.

## Source

U.S. Geological Survey, [3D Elevation Program Digital Elevation Model](https://elevation.nationalmap.gov/arcgis/rest/services/3DEPElevation/ImageServer),
accessed December 19, 2026. The request uses bilinear interpolation and
returns elevations in metres on a WGS 84 longitude and latitude grid
from 120.30°W to 119.70°W and 38.50°N to 38.80°N. Grid62 samples the
containing source pixel. It performs no vertical datum conversion.

The live service can change. To repeat a run exactly, keep your input file.
The reference TIFF had SHA-256
`5747e443d280c1b16330a666360bbad0d3a00f88de89061cec16bf0af2b31c30`.
