//go:build integration

package changelog_test

import (
	"context"
	"encoding/json"
	"io"
	"net/http"
	"strings"
	"testing"
	"time"

	"github.com/opennavo/opennavo/server/gen/publicapi"
	pipeline "github.com/opennavo/opennavo/server/internal/changelog"
	"github.com/opennavo/opennavo/server/internal/homebrew"
	"github.com/opennavo/opennavo/server/internal/service/changelog"
	"github.com/opennavo/opennavo/server/internal/service/management"
	"github.com/opennavo/opennavo/server/internal/store"
	"github.com/opennavo/opennavo/server/internal/testutil"
	"github.com/pressly/goose/v3"
	"github.com/stretchr/testify/require"
)

func TestReleaseAPIResolveFetchTimelineAndVersionBumpLifecycle(t *testing.T) {
	ctx := context.Background()
	st := testutil.NewStore(t)
	pkg, err := homebrew.Normalize("cask", json.RawMessage(`{
		"token":"secure-pipes",
		"name":["Secure Pipes"],
		"version":"2.0.20",
		"homepage":"https://secure-pipes.app/",
		"url":"https://secure-pipes.app/api/v1/releases/versions/2.0.20/download",
		"ruby_source_path":"Casks/s/secure-pipes.rb",
		"tap_git_head":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
	}`))
	require.NoError(t, err)
	require.NoError(t, st.ApplyCatalogBatch(ctx, []store.CatalogMutation{{Package: pkg}}))
	var pid int64
	require.NoError(t, st.DB.WithContext(ctx).Raw("SELECT id FROM packages WHERE token='secure-pipes'").Scan(&pid).Error)

	// Even if homebrew_commits was already resolved earlier, UnresolvedHomebrewSources picks up
	// the declarative release_api rule on the next schedule tick.
	require.NoError(t, st.DB.WithContext(ctx).Exec(`INSERT INTO changelog_sources(package_id,type,config,priority,resolved_by) VALUES(?,'homebrew_commits','{"repo":"Homebrew/homebrew-cask","path":"Casks/s/secure-pipes.rb"}',90,'auto')`, pid).Error)
	unresolved, err := st.UnresolvedHomebrewSources(ctx)
	require.NoError(t, err)
	require.Len(t, unresolved, 1)
	require.Equal(t, pid, unresolved[0].ID)

	resolver := pipeline.NewResolver("test")
	resolver.Client = &http.Client{Transport: responseTransport(func(*http.Request) (*http.Response, error) {
		t.Fatal("resolve must not request upstream")
		return nil, nil
	})}
	svc := &changelog.Service{Store: st, Resolver: resolver}
	stats, err := svc.Resolve(ctx, pid)
	require.NoError(t, err)
	require.Equal(t, 2, stats["sources"])
	require.Equal(t, true, stats["releaseApi"])

	// Once resolved, UnresolvedHomebrewSources no longer returns secure-pipes.
	unresolved, err = st.UnresolvedHomebrewSources(ctx)
	require.NoError(t, err)
	require.Empty(t, unresolved)

	var sid int64
	require.NoError(t, st.DB.WithContext(ctx).Raw("SELECT id FROM changelog_sources WHERE package_id=? AND type='release_api' AND priority=25", pid).Scan(&sid).Error)
	require.NotZero(t, sid)
	due, err := st.ChangelogDue(ctx, time.Now().Add(time.Minute), 1000)
	require.NoError(t, err)
	require.Contains(t, due, sid)

	// Fetch 2.0.20 release notes from the official JSON API.
	payload := `{"status":"success","release":{"version":"2.0.20","channel":"stable","platform":"macos","published":true,"publishedAt":"2026-12-19T15:53:32.784Z","releaseNotesUrl":null,"releaseNotes":"- Added optional reconnection.\n- Improved sleep and wake tracking."}}`
	fetcher := pipeline.NewFetcher("test")
	fetcher.HTTP.Client = &http.Client{Transport: responseTransport(func(r *http.Request) (*http.Response, error) {
		require.Equal(t, "https://secure-pipes.app/api/v1/releases/latest", r.URL.String())
		return &http.Response{
			StatusCode: http.StatusOK,
			Header:     http.Header{"Etag": {`"v2.0.20"`}},
			Body:       io.NopCloser(strings.NewReader(payload)),
		}, nil
	})}
	now := time.Now().UTC()
	svc.Fetcher = fetcher
	svc.Now = func() time.Time { return now }
	stats, err = svc.Fetch(ctx, sid)
	require.NoError(t, err)
	require.Equal(t, 1, stats["releases"])
	require.Equal(t, true, stats["changed"])
	require.Equal(t, "https://secure-pipes.app/api/v1/releases/latest", stats["source_url"])

	// The timeline now serves 2.0.20 with release_api notes, publishedAt, and fallback homepage link.
	entries, err := st.TimelineEntries(ctx, pid, "en-US")
	require.NoError(t, err)
	require.Len(t, entries, 1)
	require.Equal(t, "2.0.20", entries[0].Version)
	require.Equal(t, publicapi.ReleaseEntrySourceReleaseApi, entries[0].Source)
	require.True(t, entries[0].HasNotes)
	require.NotNil(t, entries[0].BodyMarkdown)
	require.Contains(t, *entries[0].BodyMarkdown, "Added optional reconnection.")
	require.NotNil(t, entries[0].SourceUrl)
	require.Equal(t, "https://secure-pipes.app/", *entries[0].SourceUrl)
	require.NotNil(t, entries[0].PublishedAt)

	// Admin ListChangelogSources exposes release_api ordered before homebrew_commits.
	mgmt := &management.Service{Store: st}
	listed, err := mgmt.Execute(ctx, "ListChangelogSources", management.Input{ID: pid})
	require.NoError(t, err)
	rawList, err := json.Marshal(listed)
	require.NoError(t, err)
	var sourceRows []struct {
		ID   int64  `json:"id"`
		Type string `json:"type"`
	}
	require.NoError(t, json.Unmarshal(rawList, &sourceRows))
	require.Len(t, sourceRows, 2)
	require.Equal(t, "release_api", sourceRows[0].Type)
	require.Equal(t, "homebrew_commits", sourceRows[1].Type)

	// A Homebrew version bump immediately enqueues changelog:fetch for release_api alongside homebrew_commits.
	require.NoError(t, st.DB.WithContext(ctx).Exec("DELETE FROM job_outbox").Error)
	rows, err := st.CatalogRows(ctx, "cask")
	require.NoError(t, err)
	nextPkg, err := homebrew.Normalize("cask", json.RawMessage(`{
		"token":"secure-pipes",
		"name":["Secure Pipes"],
		"version":"2.0.21",
		"homepage":"https://secure-pipes.app/",
		"url":"https://secure-pipes.app/api/v1/releases/versions/2.0.21/download",
		"ruby_source_path":"Casks/s/secure-pipes.rb",
		"tap_git_head":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
	}`))
	require.NoError(t, err)
	require.NoError(t, st.ApplyCatalogBatch(ctx, []store.CatalogMutation{{Package: nextPkg, Previous: rows["secure-pipes"]}}))
	var queued []int64
	require.NoError(t, st.DB.WithContext(ctx).Table("job_outbox").Where("job_type='changelog:fetch'").Pluck("(payload->>'sourceId')::bigint", &queued).Error)
	require.Contains(t, queued, sid)

	// Fetching 2.0.21 adds 2.0.21 while retaining 2.0.20's previously stored release notes.
	payload = `{"status":"success","release":{"version":"2.0.21","channel":"stable","platform":"macos","published":true,"publishedAt":"2026-12-22T12:00:00Z","releaseNotesUrl":"https://secure-pipes.app/releases/2.0.21","releaseNotes":"- Fixed SSH keepalive timeout."}}`
	stats, err = svc.Fetch(ctx, sid)
	require.NoError(t, err)
	require.Equal(t, 1, stats["releases"])
	require.Equal(t, true, stats["changed"])
	entries, err = st.TimelineEntries(ctx, pid, "en-US")
	require.NoError(t, err)
	require.Len(t, entries, 2)
	require.Equal(t, "2.0.21", entries[0].Version)
	require.Equal(t, "https://secure-pipes.app/releases/2.0.21", *entries[0].SourceUrl)
	require.Contains(t, *entries[0].BodyMarkdown, "Fixed SSH keepalive timeout.")
	require.Equal(t, "2.0.20", entries[1].Version)
	require.Contains(t, *entries[1].BodyMarkdown, "Added optional reconnection.")

	// Restoring an excluded package reschedules release_api too.
	_, err = st.SetPackageChangelogSettings(ctx, pid, true, store.AuditActor{})
	require.NoError(t, err)
	require.NoError(t, st.DB.WithContext(ctx).Exec("UPDATE changelog_sources SET next_fetch_at=now()+interval '2 days' WHERE package_id=?", pid).Error)
	_, err = st.SetPackageChangelogSettings(ctx, pid, false, store.AuditActor{})
	require.NoError(t, err)
	var rescheduled int64
	require.NoError(t, st.DB.WithContext(ctx).Raw("SELECT count(*) FROM changelog_sources WHERE package_id=? AND next_fetch_at<=now()", pid).Scan(&rescheduled).Error)
	require.Equal(t, int64(2), rescheduled)

	// Manual override protects release_api config from auto re-resolution.
	require.NoError(t, st.DB.WithContext(ctx).Exec(`UPDATE changelog_sources SET resolved_by='manual', config='{"url":"https://custom.example/latest","versionPath":"v","notesPath":"n"}' WHERE id=?`, sid).Error)
	unresolved, err = st.UnresolvedHomebrewSources(ctx)
	require.NoError(t, err)
	require.Empty(t, unresolved)
}

func TestReleaseAPIConfigChangeAndRuleRemovalLifecycle(t *testing.T) {
	ctx := context.Background()
	st := testutil.NewStore(t)

	// Package 1: secure-pipes has an active embedded release_api rule; simulate an older auto config
	// that had already ingested releases under an obsolete URL.
	sp, err := homebrew.Normalize("cask", json.RawMessage(`{
		"token":"secure-pipes",
		"name":["Secure Pipes"],
		"version":"2.0.20",
		"homepage":"https://secure-pipes.app/",
		"ruby_source_path":"Casks/s/secure-pipes.rb",
		"tap_git_head":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
	}`))
	require.NoError(t, err)
	// Package 2: no embedded release_api rule (simulates a rule removed from release-api-sources.json).
	removedPkg, err := homebrew.Normalize("cask", json.RawMessage(`{
		"token":"removed-release-api-rule",
		"name":["Removed Rule App"],
		"version":"1.0.0",
		"homepage":"https://removed.example/",
		"ruby_source_path":"Casks/r/removed-release-api-rule.rb",
		"tap_git_head":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
	}`))
	require.NoError(t, err)
	// Package 3: manual release_api source without an embedded rule must remain active & untouched.
	manualPkg, err := homebrew.Normalize("cask", json.RawMessage(`{
		"token":"manual-release-api-app",
		"name":["Manual Rule App"],
		"version":"1.0.0",
		"homepage":"https://manual.example/",
		"ruby_source_path":"Casks/m/manual-release-api-app.rb",
		"tap_git_head":"cccccccccccccccccccccccccccccccccccccccc"
	}`))
	require.NoError(t, err)
	require.NoError(t, st.ApplyCatalogBatch(ctx, []store.CatalogMutation{
		{Package: sp},
		{Package: removedPkg},
		{Package: manualPkg},
	}))

	var spID, removedID, manualID int64
	require.NoError(t, st.DB.Raw("SELECT id FROM packages WHERE token='secure-pipes'").Scan(&spID).Error)
	require.NoError(t, st.DB.Raw("SELECT id FROM packages WHERE token='removed-release-api-rule'").Scan(&removedID).Error)
	require.NoError(t, st.DB.Raw("SELECT id FROM packages WHERE token='manual-release-api-app'").Scan(&manualID).Error)

	// 1) Stale auto config on secure-pipes: out of scope until re-resolved, and re-resolving drops old releases.
	oldCfg := `{"url":"https://old.secure-pipes.app/api/latest","versionPath":"release.version","notesPath":"release.releaseNotes"}`
	require.NoError(t, st.DB.Exec(`INSERT INTO changelog_sources(package_id,type,config,priority,resolved_by,next_fetch_at) VALUES(?,'release_api',?::jsonb,25,'auto',now()-interval '1 minute')`, spID, oldCfg).Error)
	require.NoError(t, st.DB.Exec(`INSERT INTO releases(package_id,source,source_key,version,source_url,body_markdown,source_locale) VALUES(?,'release_api','2.0.20','2.0.20','https://old.secure-pipes.app/notes/2.0.20','Old notes','en-US')`, spID).Error)

	var spSID int64
	require.NoError(t, st.DB.Raw("SELECT id FROM changelog_sources WHERE package_id=? AND type='release_api'", spID).Scan(&spSID).Error)
	due, err := st.ChangelogDue(ctx, time.Now().Add(time.Minute), 1000)
	require.NoError(t, err)
	require.NotContains(t, due, spSID, "stale auto release_api config must not be scheduled before re-resolution")

	resolver := pipeline.NewResolver("test")
	svc := &changelog.Service{Store: st, Resolver: resolver}
	_, err = svc.Resolve(ctx, spID)
	require.NoError(t, err)

	var spReleaseCount int
	require.NoError(t, st.DB.Raw("SELECT count(*) FROM releases WHERE package_id=? AND source='release_api'", spID).Scan(&spReleaseCount).Error)
	require.Zero(t, spReleaseCount, "config change on auto release_api must clear releases from old config")

	// After updating to the current rule config, re-saving the same config preserves newly stored releases.
	require.NoError(t, st.DB.Exec(`INSERT INTO releases(package_id,source,source_key,version,source_url,body_markdown,source_locale) VALUES(?,'release_api','2.0.20','2.0.20','https://secure-pipes.app/','Current notes','en-US')`, spID).Error)
	_, err = svc.Resolve(ctx, spID)
	require.NoError(t, err)
	require.NoError(t, st.DB.Raw("SELECT count(*) FROM releases WHERE package_id=? AND source='release_api'", spID).Scan(&spReleaseCount).Error)
	require.Equal(t, 1, spReleaseCount, "idempotent re-resolve with unchanged config must preserve current releases")

	// 2) Orphaned auto release_api source (rule removed) + manual release_api source (no rule, editor-owned).
	require.NoError(t, st.DB.Exec(`INSERT INTO changelog_sources(package_id,type,config,priority,resolved_by,next_fetch_at) VALUES(?,'release_api',?::jsonb,25,'auto',now()-interval '1 minute')`, removedID, oldCfg).Error)
	require.NoError(t, st.DB.Exec(`INSERT INTO releases(package_id,source,source_key,version,source_url,body_markdown,source_locale) VALUES(?,'release_api','1.0.0','1.0.0','https://removed.example/1.0.0','Stale removed notes','en-US')`, removedID).Error)
	require.NoError(t, st.DB.Exec(`INSERT INTO changelog_sources(package_id,type,config,priority,resolved_by,next_fetch_at) VALUES(?,'release_api',?::jsonb,25,'manual',now()-interval '1 minute')`, manualID, oldCfg).Error)
	require.NoError(t, st.DB.Exec(`INSERT INTO releases(package_id,source,source_key,version,source_url,body_markdown,source_locale) VALUES(?,'release_api','1.0.0','1.0.0','https://manual.example/1.0.0','Manual notes','en-US')`, manualID).Error)

	var removedSID, manualSID int64
	require.NoError(t, st.DB.Raw("SELECT id FROM changelog_sources WHERE package_id=? AND type='release_api'", removedID).Scan(&removedSID).Error)
	require.NoError(t, st.DB.Raw("SELECT id FROM changelog_sources WHERE package_id=? AND type='release_api'", manualID).Scan(&manualSID).Error)

	// Even before pruning runs, changelogSourceScope and TimelineEntries exclude the orphaned auto source
	// while keeping the manual source schedulable and visible.
	due, err = st.ChangelogDue(ctx, time.Now().Add(time.Minute), 1000)
	require.NoError(t, err)
	require.NotContains(t, due, removedSID)
	require.Contains(t, due, manualSID)
	_, err = st.ChangelogState(ctx, removedSID)
	require.Error(t, err)

	entries, err := st.TimelineEntries(ctx, removedID, "en-US")
	require.NoError(t, err)
	require.Len(t, entries, 1)
	require.False(t, entries[0].HasNotes, "orphaned auto release_api notes must not render on timeline")

	// Pruning deletes the orphaned auto source and its releases while preserving the manual source and secure-pipes.
	pruned, err := st.PruneRemovedAutoReleaseAPISources(ctx)
	require.NoError(t, err)
	require.Equal(t, 1, pruned)

	var count int
	require.NoError(t, st.DB.Raw("SELECT count(*) FROM changelog_sources WHERE package_id=? AND type='release_api'", removedID).Scan(&count).Error)
	require.Zero(t, count)
	require.NoError(t, st.DB.Raw("SELECT count(*) FROM releases WHERE package_id=? AND source='release_api'", removedID).Scan(&count).Error)
	require.Zero(t, count)

	require.NoError(t, st.DB.Raw("SELECT count(*) FROM changelog_sources WHERE package_id=? AND type='release_api'", manualID).Scan(&count).Error)
	require.Equal(t, 1, count)
	require.NoError(t, st.DB.Raw("SELECT count(*) FROM releases WHERE package_id=? AND source='release_api'", manualID).Scan(&count).Error)
	require.Equal(t, 1, count)

	// 3) Verify 00142/00143 constraints are validated and Down migration succeeds even with release_api data present.
	var validated int
	require.NoError(t, st.DB.Raw(`SELECT count(*) FROM pg_constraint WHERE conname IN ('changelog_sources_type_check','releases_source_check') AND convalidated`).Scan(&validated).Error)
	require.Equal(t, 2, validated)

	sqlDB, err := st.DB.DB()
	require.NoError(t, err)
	require.NoError(t, goose.DownToContext(ctx, sqlDB, ".", 141))
	require.NoError(t, st.DB.Raw("SELECT count(*) FROM releases WHERE source='release_api'").Scan(&count).Error)
	require.Zero(t, count)
	require.NoError(t, st.DB.Raw("SELECT count(*) FROM changelog_sources WHERE type='release_api'").Scan(&count).Error)
	require.Zero(t, count)
	require.NoError(t, goose.UpContext(ctx, sqlDB, "."))
}
