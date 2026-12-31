package observability

import (
	"context"
	"sync"
	"time"

	"github.com/opennavo/opennavo/server/internal/store"
	"github.com/prometheus/client_golang/prometheus"
	"golang.org/x/sync/singleflight"
)

const businessMetricsTTL = 30 * time.Second

type BusinessMetrics struct {
	Store  *store.Store
	Now    func() time.Time
	load   func(context.Context, time.Time) (store.MetricState, error)
	ttl    time.Duration
	flight singleflight.Group
	mu     sync.Mutex
	loaded time.Time
	state  store.MetricState
	err    error
	desc   map[string]*prometheus.Desc
}

func NewBusinessMetrics(st *store.Store) *BusinessMetrics {
	m := &BusinessMetrics{Store: st, ttl: businessMetricsTTL, desc: map[string]*prometheus.Desc{}}
	for name, labels := range map[string][]string{
		"content_translation_requests_total": {"entity", "status"}, "content_translation_tokens_total": {"entity", "status"},
		"sync_runs_total": {"job", "status"}, "catalog_packages": {"kind"}, "changelog_fetch_total": {"source", "status"}, "changelog_due_sources": {}, "github_ratelimit_remaining": {},
		"catalog_last_success_timestamp_seconds": {}, "opennavo_metrics_collection_success": {},
		"snapshot_revocation_generation_gap": {}, "snapshot_purge_debt_age_seconds": {}, "snapshot_latest_unavailable_seconds": {}, "catalog_snapshots_retained": {},
	} {
		m.desc[name] = prometheus.NewDesc(name, "OpenNavo "+name, labels, nil)
	}
	return m
}
func (m *BusinessMetrics) Describe(ch chan<- *prometheus.Desc) {
	for _, d := range m.desc {
		ch <- d
	}
}

func (m *BusinessMetrics) snapshot() (store.MetricState, error) {
	ttl := m.ttl
	if ttl <= 0 {
		ttl = businessMetricsTTL
	}
	nowFn := func() time.Time { return time.Now().UTC() }
	if m.Now != nil {
		nowFn = func() time.Time { return m.Now().UTC() }
	}
	now := nowFn()
	m.mu.Lock()
	if !m.loaded.IsZero() && now.Sub(m.loaded) <= ttl {
		state, err := m.state, m.err
		m.mu.Unlock()
		return state, err
	}
	m.mu.Unlock()

	type metricResult struct {
		state store.MetricState
		err   error
	}
	val, _, _ := m.flight.Do("state", func() (any, error) {
		refreshAt := nowFn()
		m.mu.Lock()
		if !m.loaded.IsZero() && refreshAt.Sub(m.loaded) <= ttl {
			cached := metricResult{state: m.state, err: m.err}
			m.mu.Unlock()
			return cached, nil
		}
		m.mu.Unlock()

		ctx, cancel := context.WithTimeout(context.Background(), 3*time.Second)
		defer cancel()
		var state store.MetricState
		var err error
		if m.load != nil {
			state, err = m.load(ctx, refreshAt)
		} else {
			state, err = m.Store.MetricState(ctx, refreshAt)
		}
		m.mu.Lock()
		m.state, m.err, m.loaded = state, err, refreshAt
		m.mu.Unlock()
		return metricResult{state: state, err: err}, nil
	})
	res := val.(metricResult)
	return res.state, res.err
}

func (m *BusinessMetrics) Collect(ch chan<- prometheus.Metric) {
	state, err := m.snapshot()
	emit := func(name string, kind prometheus.ValueType, value float64, labels ...string) {
		ch <- prometheus.MustNewConstMetric(m.desc[name], kind, value, labels...)
	}
	if err != nil {
		emit("opennavo_metrics_collection_success", prometheus.GaugeValue, 0)
		return
	}
	emit("opennavo_metrics_collection_success", prometheus.GaugeValue, 1)
	for _, row := range state.Translations {
		emit("content_translation_requests_total", prometheus.CounterValue, float64(row.Requests), row.Entity, row.Status)
		emit("content_translation_tokens_total", prometheus.CounterValue, float64(row.Tokens), row.Entity, row.Status)
	}
	jobs := map[string]int64{}
	fetches := map[string]int64{}
	lastSuccess := float64(0)
	for _, r := range state.Jobs {
		jobs[r.JobType+"\x00"+r.Status] += r.Runs
		if r.JobType == "changelog:fetch" {
			fetches[r.Source+"\x00"+r.Status] += r.Runs
		}
		if r.JobType == "catalog:sync" && r.Status == "succeeded" {
			lastSuccess = max(lastSuccess, float64(r.LastFinishedAt.Unix()))
		}
	}
	if len(jobs) == 0 {
		jobs["catalog:sync\x00succeeded"] = 0
	}
	if len(fetches) == 0 {
		fetches["unknown\x00succeeded"] = 0
	}
	for key, value := range jobs {
		a, b := metricLabels(key)
		emit("sync_runs_total", prometheus.CounterValue, float64(value), a, b)
	}
	for key, value := range fetches {
		a, b := metricLabels(key)
		emit("changelog_fetch_total", prometheus.CounterValue, float64(value), a, b)
	}
	packages := map[string]int64{"cask": 0, "formula": 0}
	for _, r := range state.Packages {
		packages[r.Kind] = r.Count
	}
	for kind, value := range packages {
		emit("catalog_packages", prometheus.GaugeValue, float64(value), kind)
	}
	emit("changelog_due_sources", prometheus.GaugeValue, float64(state.ChangelogDue))
	emit("github_ratelimit_remaining", prometheus.GaugeValue, float64(state.GitHubRemaining))
	emit("catalog_last_success_timestamp_seconds", prometheus.GaugeValue, lastSuccess)
	emit("snapshot_revocation_generation_gap", prometheus.GaugeValue, float64(state.SnapshotRevocationGap))
	emit("snapshot_purge_debt_age_seconds", prometheus.GaugeValue, state.OldestPurgeDebtSeconds)
	emit("snapshot_latest_unavailable_seconds", prometheus.GaugeValue, state.SnapshotUnavailableSeconds)
	emit("catalog_snapshots_retained", prometheus.GaugeValue, float64(state.CatalogSnapshotsRetained))

}
func metricLabels(key string) (string, string) {
	for index, c := range key {
		if c == 0 {
			return key[:index], key[index+1:]
		}
	}
	return key, ""
}
