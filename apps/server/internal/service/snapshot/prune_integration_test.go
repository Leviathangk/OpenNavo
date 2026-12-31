//go:build integration

package snapshot

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"net/http/httptest"
	"strings"
	"testing"
	"time"

	"github.com/opennavo/opennavo/server/internal/domain"
	"github.com/opennavo/opennavo/server/internal/homebrew"
	"github.com/opennavo/opennavo/server/internal/observability"
	"github.com/opennavo/opennavo/server/internal/service/maintenance"
	"github.com/opennavo/opennavo/server/internal/storage"
	"github.com/opennavo/opennavo/server/internal/store"
	"github.com/opennavo/opennavo/server/internal/testutil"
	"github.com/prometheus/client_golang/prometheus"
	"github.com/prometheus/client_golang/prometheus/promhttp"
	"github.com/stretchr/testify/require"
)

type timedMemoryObject struct {
	data     []byte
	modified time.Time
}

type timedMemoryObjects struct {
	now           func() time.Time
	items         map[string]timedMemoryObject
	failDeleteKey string
}

func newTimedMemoryObjects(now func() time.Time) *timedMemoryObjects {
	return &timedMemoryObjects{now: now, items: map[string]timedMemoryObject{}}
}

func (m *timedMemoryObjects) Put(_ context.Context, key string, data []byte, _ string) error {
	m.items[key] = timedMemoryObject{data: bytes.Clone(data), modified: m.now().UTC()}
	return nil
}

func (m *timedMemoryObjects) URL(key string) string { return "https://cdn.example.test/" + key }

func (m *timedMemoryObjects) List(_ context.Context, prefix string) ([]string, error) {
	keys := []string{}
	for key := range m.items {
		if strings.HasPrefix(key, prefix) {
			keys = append(keys, key)
		}
	}
	return keys, nil
}

func (m *timedMemoryObjects) ListObjects(_ context.Context, prefix string) ([]storage.ObjectInfo, error) {
	out := []storage.ObjectInfo{}
	for key, item := range m.items {
		if strings.HasPrefix(key, prefix) {
			out = append(out, storage.ObjectInfo{Key: key, Modified: item.modified})
		}
	}
	return out, nil
}

func (m *timedMemoryObjects) Delete(_ context.Context, key string) error {
	if m.failDeleteKey != "" && key == m.failDeleteKey {
		return errors.New("simulated delete failure")
	}
	delete(m.items, key)
	return nil
}

func TestSnapshotPruneRetentionSafetyAndMaintenanceWiring(t *testing.T) {
	ctx := context.Background()
	st := testutil.NewStore(t)
	now := time.Date(2026, 12, 31, 0, 0, 0, 0, time.UTC)
	objects := newTimedMemoryObjects(func() time.Time { return now })
	svc := &Service{Store: st, Objects: objects, Now: func() time.Time { return now }}

	buildVersion := func(version string, at time.Time) {
		t.Helper()
		now = at
		p, err := homebrew.Normalize("cask", json.RawMessage(`{"token":"prune-demo","name":["Prune Demo"],"version":"`+version+`","desc":"Demo `+version+`"}`))
		require.NoError(t, err)
		require.NoError(t, st.ApplyCatalogBatch(ctx, []store.CatalogMutation{{Package: p}}))
		stats, err := svc.Build(ctx)
		require.NoError(t, err)
		require.NotEqual(t, true, stats["skipped"])
	}

	// Build 5 distinct snapshots across 10 hours:
	// v1 (+0h) and v2 (+1h) are outside both keepRecent=3 and the 6h grace window at +10h.
	// v3 (+2h) and v4 (+3h) are older than 6h at +10h, but MUST survive via keepRecent=3.
	// v5 (+10h) is the active snapshot.
	baseTime := now
	buildVersion("1", baseTime)
	buildVersion("2", baseTime.Add(1*time.Hour))
	buildVersion("3", baseTime.Add(2*time.Hour))
	buildVersion("4", baseTime.Add(3*time.Hour))
	buildVersion("5", baseTime.Add(10*time.Hour))

	// Inject an expired orphan (interrupted upload) and a recent in-flight orphan.
	objects.items["snapshots/orphan-old.json.gz"] = timedMemoryObject{
		data:     []byte("old orphan"),
		modified: baseTime.Add(-2 * time.Hour),
	}
	objects.items["snapshots/orphan-recent.json.gz"] = timedMemoryObject{
		data:     []byte("recent orphan"),
		modified: baseTime.Add(9 * time.Hour),
	}
	// Inject a non-.json.gz file under snapshots/ to verify only archive files are pruned.
	objects.items["snapshots/README.txt"] = timedMemoryObject{
		data:     []byte("keep"),
		modified: baseTime.Add(-24 * time.Hour),
	}

	// 5 builds * 12 files + latest.json + 2 orphans + 1 README = 64 objects.
	require.Len(t, objects.items, 64)

	// Simulate a delete failure first: expired DB rows must remain until all expired objects are deleted.
	objects.failDeleteKey = "snapshots/orphan-old.json.gz"
	_, err := svc.Prune(ctx)
	require.ErrorContains(t, err, "simulated delete failure")
	var snapCount int64
	require.NoError(t, st.DB.Table("catalog_snapshots").Count(&snapCount).Error)
	require.Equal(t, int64(5), snapCount)

	// Clear the fault and run through maintenance.Service.Run to verify full wiring.
	objects.failDeleteKey = ""
	maint := &maintenance.Service{
		Store:   st,
		Objects: objects,
		Now:     func() time.Time { return now },
		PruneSnapshots: func(ctx context.Context) (int64, int64, error) {
			res, err := svc.Prune(ctx)
			return res.ObjectsDeleted, res.RecordsDeleted, err
		},
	}
	stats, err := maint.Run(ctx)
	require.NoError(t, err)
	require.Equal(t, int64(2), stats["snapshotRecords"])
	// Between the failed run and the retry, all 2*12 expired bundle files + 1 old orphan = 25 objects are gone.
	require.Len(t, objects.items, 64-25)
	require.Contains(t, objects.items, "snapshots/latest.json")
	require.Contains(t, objects.items, "snapshots/orphan-recent.json.gz")
	require.Contains(t, objects.items, "snapshots/README.txt")
	require.NotContains(t, objects.items, "snapshots/orphan-old.json.gz")

	require.NoError(t, st.DB.Table("catalog_snapshots").Count(&snapCount).Error)
	require.Equal(t, int64(3), snapCount)
	var manifestConfigCount int64
	require.NoError(t, st.DB.Table("app_config").Where("key LIKE 'catalog.snapshotManifest:%' OR key LIKE 'catalog.snapshotModernBase:%'").Count(&manifestConfigCount).Error)
	require.Equal(t, int64(6), manifestConfigCount, "each of the 3 kept snapshots keeps both legacy and modern config rows")

	// Both legacy and modern Latest() responses must reference existing objects.
	for _, ctxCase := range []context.Context{ctx, domain.WithAllCatalogLocales(ctx, true)} {
		info, err := svc.Latest(ctxCase)
		require.NoError(t, err)
		require.Contains(t, objects.items, store.SnapshotKeyFromURL(info.Url))
		rawPacks, err := json.Marshal(info.TextPacks)
		require.NoError(t, err)
		var packs map[string]struct{ URL string }
		require.NoError(t, json.Unmarshal(rawPacks, &packs))
		for _, pack := range packs {
			require.Contains(t, objects.items, store.SnapshotKeyFromURL(pack.URL))
		}
	}

	// Verify Prometheus exports catalog_snapshots_retained = 3.
	registry := prometheus.NewRegistry()
	registry.MustRegister(observability.NewBusinessMetrics(st))
	w := httptest.NewRecorder()
	promhttp.HandlerFor(registry, promhttp.HandlerOpts{}).ServeHTTP(w, httptest.NewRequest("GET", "/metrics", nil))
	require.Contains(t, w.Body.String(), "catalog_snapshots_retained 3")

	// Worker-down safety: even 30 days later with no new builds, the 3 latest snapshots remain untouched,
	// while the previously-recent orphan expires and is cleaned up.
	now = baseTime.Add(30 * 24 * time.Hour)
	res, err := svc.Prune(ctx)
	require.NoError(t, err)
	require.False(t, res.Skipped)
	require.Equal(t, int64(1), res.ObjectsDeleted, "only orphan-recent.json.gz expires")
	require.Equal(t, int64(0), res.RecordsDeleted)
	require.NotContains(t, objects.items, "snapshots/orphan-recent.json.gz")
	require.Len(t, objects.items, 3*12+2, "3 complete bundles + latest.json + README.txt")

	// Pending privacy revocation: Prune must skip so Build/RevokePrivate owns full revocation.
	require.NoError(t, st.DB.Exec(`INSERT INTO package_meta(package_id,private,visibility_reason) SELECT id,true,'Owner decision' FROM packages WHERE token='prune-demo'`).Error)
	res, err = svc.Prune(ctx)
	require.NoError(t, err)
	require.True(t, res.Skipped)
	require.Zero(t, res.ObjectsDeleted)
	require.Zero(t, res.RecordsDeleted)
}
