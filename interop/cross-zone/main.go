// Command cross-zone prints the heights that Go reads from the surveys of
// fixture.rs.
//
// It shares no code with Grid62. icechunk-go and zarr-go read the storage formats
// in plain Go, while Python's icechunk package contains the same Rust code as
// Grid62. geodesy-go converts the coordinates.
package main

import (
	"context"
	"encoding/json"
	"fmt"
	"log"
	"math"
	"os"
	"path/filepath"

	"github.com/solomonsealed/geodesy-go"
	"github.com/solomonsealed/icechunk-go"
	"github.com/solomonsealed/icechunk-go/icezarr"
	"github.com/solomonsealed/icechunk-go/storage"
	"github.com/solomonsealed/zarr-go"
)

type survey struct {
	Layer, Native, Units string
	Grid                 struct {
		EPSG      int
		Transform [6]float64
		Shape     [2]int
	}
	Snapshots map[string]struct{ ID string }
}

func main() {
	log.SetFlags(0)
	if len(os.Args) != 2 {
		log.Fatal("usage: go run . DIRECTORY")
	}
	ctx := context.Background()
	document, err := os.ReadFile(filepath.Join(os.Args[1], "expected.json"))
	check(err)
	var s survey
	check(json.Unmarshal(document, &s))
	files := storage.NewLocal(filepath.Join(os.Args[1], "icechunk"))
	repo, err := icechunk.Open(ctx, files, nil)
	check(err)
	heights := map[string][]*float32{}
	for name, snapshot := range s.Snapshots {
		log.SetPrefix(fmt.Sprintf("%s %s, Go: ", name, snapshot.ID))
		id, err := icechunk.ParseSnapshotID(snapshot.ID)
		check(err)
		session, err := repo.ReadonlySession(ctx, icechunk.AtSnapshot(id))
		check(err)
		heights[name] = s.sample(ctx, session)
	}
	check(json.NewEncoder(os.Stdout).Encode(heights))
}

func check(err error) {
	if err != nil {
		log.Fatal(err)
	}
}

// sample returns the native cell around each output centre in row-major order,
// or nil if the primary zone of the centre has no height there.
func (s *survey) sample(ctx context.Context, session *icechunk.Session) []*float32 {
	grid, err := geodesy.CRSFromCode(fmt.Sprintf("EPSG:%d", s.Grid.EPSG))
	check(err)
	type centre struct {
		cell     int
		lon, lat float64
	}
	zones := map[int][]centre{}
	heights := make([]*float32, s.Grid.Shape[0]*s.Grid.Shape[1])
	for cell := range heights {
		row := float64(cell/s.Grid.Shape[1]) + 0.5
		col := float64(cell%s.Grid.Shape[1]) + 0.5
		t := s.Grid.Transform
		lon, lat, err := grid.Inverse(t[0]*col+t[1]*row+t[2], t[3]*col+t[4]*row+t[5])
		check(err)
		// UTM zones are 6 degrees wide. Zone 31 starts at Greenwich.
		zone := 31 + int(math.Floor(lon/6))
		zones[zone] = append(zones[zone], centre{cell, lon, lat})
	}

	for zone, centres := range zones {
		path := fmt.Sprintf("%02d/%s/%s/%s", zone, s.Layer, s.Native, s.Layer)
		array, err := icezarr.OpenArray(ctx, session, path, nil)
		check(err)
		attributes, err := json.Marshal(array.Attributes())
		check(err)
		var stored struct {
			Units     string
			CRS       string     `json:"proj:code"`
			Transform [6]float64 `json:"spatial:transform"`
		}
		check(json.Unmarshal(attributes, &stored))
		if stored.Units != s.Units {
			log.Fatalf("%s holds units %s", path, stored.Units)
		}
		crs, err := geodesy.CRSFromCode(stored.CRS)
		check(err)
		rows, cols := make([]int64, len(centres)), make([]int64, len(centres))
		for i, c := range centres {
			x, y, err := crs.Forward(c.lon, c.lat)
			check(err)
			rows[i] = int64(math.Floor((y - stored.Transform[5]) / stored.Transform[4]))
			cols[i] = int64(math.Floor((x - stored.Transform[2]) / stored.Transform[0]))
		}
		cells, err := array.GetCoordinates(ctx, rows, cols)
		check(err)
		values, err := zarr.Convert[float32](cells)
		check(err)
		for i, c := range centres {
			if !math.IsNaN(float64(values[i])) {
				heights[c.cell] = &values[i]
			}
		}
	}
	return heights
}
