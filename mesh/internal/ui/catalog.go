package ui

import (
	"context"
	"net/http"
	"strings"

	"boltrun.dev/mesh/internal/cluster"
)

// Report only the controller's verified catalog. A worker may permit inference
// without allowing status probes, and the client cannot choose new peers.
func (a *service) catalog(ctx context.Context, w http.ResponseWriter, path string) {
	list, err := a.router.Node.Cache.ListContext(ctx)
	if err != nil {
		fail(w, http.StatusInternalServerError, "catalog unavailable")
		return
	}
	lookup, single := strings.CutPrefix(path, "/v1/models/")
	items := make([]map[string]any, 0, len(list))
	for _, m := range list {
		id := m.ID()
		if single && cluster.ModelID(lookup) != id {
			continue
		}
		if single {
			id = lookup
		} else if id == cluster.SampleID {
			id = "stories"
		}
		item := map[string]any{"object": "model", "id": id, "owned_by": "local", "created": 0}
		if single {
			cluster.JSON(w, item)
			return
		}
		items = append(items, item)
	}
	if single {
		fail(w, http.StatusNotFound, "model absent from local catalog")
		return
	}
	cluster.JSON(w, map[string]any{"object": "list", "data": items})
}
