//go:build integration

package catalog_test

import (
	"context"
	"strconv"
	"strings"
	"testing"

	"github.com/opennavo/opennavo/server/gen/publicapi"
	"github.com/opennavo/opennavo/server/internal/cache"
	"github.com/opennavo/opennavo/server/internal/seo"
	"github.com/opennavo/opennavo/server/internal/service/catalog"
	"github.com/opennavo/opennavo/server/internal/store"
	"github.com/opennavo/opennavo/server/internal/testutil"
	"github.com/stretchr/testify/require"
)

// Sitemap pages read the versions-page notes facts the page-state job stored and never recount releases: an app
// whose facts are missing (not reached yet, or reset by a migration) keeps its versions page out until they are stored.
func TestSitemapUsesStoredNotesFactsAndWaitsForMissingOnes(t *testing.T) {
	st := testutil.NewSEOStore(t)
	ctx := context.Background()
	// Meet 72a38e4's popularity gate so this test continues to isolate stored notes readiness.
	require.NoError(t, st.DB.Exec(`INSERT INTO packages(id,kind,token,full_token,tap,name,version,version_base,raw,raw_hash,desc_en,installs_30d,rank_30d)
 VALUES(902,'cask','notes-sitemap','notes-sitemap','homebrew/cask','Notes Sitemap','3','3','{}','fixture','Useful fixture application',50,1);
 UPDATE seo_settings SET settings=jsonb_set(settings,'{pages}','{"versionsSitemap":true}')`).Error)
	for _, locale := range seo.Locales {
		require.NoError(t, st.DB.Exec(`INSERT INTO package_i18n(package_id,locale,source_locale,summary,description,status,source_hash,source)
 VALUES(902,?,'en-US','Useful fixture application','Complete fixture description','machine',repeat('a',64),'rule')`, locale).Error)
	}
	for _, version := range []string{"1", "2", "3"} {
		require.NoError(t, st.DB.Exec(`INSERT INTO package_versions(package_id,version,version_base) VALUES(902,?,?)`, version, version).Error)
		require.NoError(t, st.DB.Exec(`INSERT INTO releases(package_id,source,source_key,version,body_markdown,source_url,source_locale)
 VALUES(902,'manual',?,?,?,'https://vendor.example/notes','en-US')`, version, version, strings.Repeat("Improved sync reliability for large libraries. ", 4)).Error)
	}
	svc := &catalog.PublicService{Store: st}
	versions := func() publicapi.PageDecision {
		t.Helper()
		page, err := svc.Sitemap(ctx, "apps", 1, 100)
		require.NoError(t, err)
		require.Len(t, page.Records, 1)
		for _, locale := range *page.Records[0].Locales {
			if locale.Locale == "en-US" {
				return locale.Pages.Versions
			}
		}
		t.Fatal("English is not listed")
		return publicapi.PageDecision{}
	}
	missing := versions()
	require.Equal(t, "noindex, follow", string(missing.Robots), "no facts are stored before the job runs")
	require.False(t, missing.InSitemap)
	count, err := st.RefreshPackagePageStates(ctx, 100)
	require.NoError(t, err)
	require.Equal(t, 1, count)
	stored := versions()
	require.Equal(t, seo.IndexableRobots, string(stored.Robots), "English notes pass the thin-page rule")
	require.True(t, stored.InSitemap)
	require.True(t, stored.Announce)
	// With facts stored, the sitemap does not recount: blanking the notes changes nothing until the job runs.
	require.NoError(t, st.DB.Exec("UPDATE releases SET body_markdown='' WHERE package_id=902").Error)
	require.Equal(t, stored, versions())
	// Facts reset by a migration leave the page out instead of being counted live.
	require.NoError(t, st.DB.Exec("UPDATE package_page_state SET notes_entries=NULL WHERE package_id=902").Error)
	reset := versions()
	require.Equal(t, "noindex, follow", string(reset.Robots))
	require.False(t, reset.InSitemap)
	// The backfill stores the current facts, which see the blank notes.
	filled, err := st.BackfillPageNotes(ctx, 10)
	require.NoError(t, err)
	require.Equal(t, 1, filled)
	thin := versions()
	require.Equal(t, "noindex, follow", string(thin.Robots))
	require.Equal(t, "thin_notes_page", string(thin.Reason))
	require.False(t, thin.InSitemap)
	require.False(t, thin.Announce)
}

// Pages above SitemapPageSize are rejected rather than computed.
func TestSitemapRejectsPagesAboveTheLimit(t *testing.T) {
	svc := &catalog.PublicService{}
	_, err := svc.Sitemap(context.Background(), "apps", 1, catalog.SitemapPageSize+1)
	require.Error(t, err)
}

// A later versions page is listed once its own notes pass the same threshold, so the sitemap can
// name paginated release histories without advertising a thin page.
func TestSitemapListsLaterVersionsPagesWithEnoughNotes(t *testing.T) {
	st := testutil.NewSEOStore(t)
	ctx := context.Background()
	require.NoError(t, st.DB.Exec(`INSERT INTO packages(id,kind,token,full_token,tap,name,version,version_base,raw,raw_hash,desc_en,installs_30d,rank_30d)
 VALUES(904,'cask','later-versions','later-versions','homebrew/cask','Later Versions','27','27','{}','fixture','Useful fixture application',50,1)`).Error)
	require.NoError(t, st.DB.Exec(`INSERT INTO package_i18n(package_id,locale,source_locale,summary,description,status,source_hash,source)
 VALUES(904,'en-US','en-US','Useful fixture application','Complete fixture description','source',repeat('a',64),'rule')`).Error)
	notes := strings.Repeat("Improved sync reliability for large libraries. ", 4)
	for i := 1; i <= 27; i++ {
		version := strconv.Itoa(i)
		require.NoError(t, st.DB.Exec(`INSERT INTO package_versions(package_id,version,version_base) VALUES(904,?,?)`, version, version).Error)
		require.NoError(t, st.DB.Exec(`INSERT INTO releases(package_id,source,source_key,version,body_markdown,source_url,source_locale)
 VALUES(904,'manual',?,?,?,'https://vendor.example/notes','en-US')`, version, version, notes).Error)
	}
	svc := &catalog.PublicService{Store: st}
	laterPages := func() []int {
		t.Helper()
		page, err := svc.Sitemap(ctx, "apps", 1, 100)
		require.NoError(t, err)
		for _, record := range page.Records {
			if record.Token != "later-versions" {
				continue
			}
			for _, locale := range *record.Locales {
				if locale.Locale == "en-US" && locale.VersionsPages != nil {
					return *locale.VersionsPages
				}
			}
		}
		return nil
	}
	require.Empty(t, laterPages(), "no later page decision before the page-state job runs")
	count, err := st.RefreshPackagePageStates(ctx, 100)
	require.NoError(t, err)
	require.Equal(t, 1, count)
	require.Empty(t, laterPages(), "paginated ?page=2+ versions URLs are omitted from XML sitemaps")
}

// Page 1 and page 2 are judged separately: when page 1's notes are thin, a qualifying page 2 is still
// listed, and the release page the app requests reports the same inclusion as the sitemap.
func TestSitemapListsLaterVersionsPagesWhenPageOneIsThin(t *testing.T) {
	st := testutil.NewSEOStore(t)
	ctx := context.Background()
	require.NoError(t, st.DB.Exec(`INSERT INTO packages(id,kind,token,full_token,tap,name,version,version_base,raw,raw_hash,desc_en,installs_30d,rank_30d)
 VALUES(905,'cask','thin-first-versions','thin-first-versions','homebrew/cask','Thin First Versions','27','27','{}','fixture','Useful fixture application',50,1)`).Error)
	require.NoError(t, st.DB.Exec(`INSERT INTO package_i18n(package_id,locale,source_locale,summary,description,status,source_hash,source)
 VALUES(905,'en-US','en-US','Useful fixture application','Complete fixture description','source',repeat('a',64),'rule')`).Error)
	require.NoError(t, st.DB.Exec(`UPDATE seo_settings SET settings=jsonb_set(settings,'{pages}','{"versionsSitemap":true}')`).Error)
	notes := strings.Repeat("Improved sync reliability for large libraries. ", 4)
	for i := 1; i <= 27; i++ {
		version := strconv.Itoa(i)
		// Only the three oldest releases sit on page 2, so page 1 counts no notes while page 2 qualifies.
		body := ""
		if i <= 3 {
			body = notes
		}
		require.NoError(t, st.DB.Exec(`INSERT INTO package_versions(package_id,version,version_base) VALUES(905,?,?)`, version, version).Error)
		require.NoError(t, st.DB.Exec(`INSERT INTO releases(package_id,source,source_key,version,body_markdown,source_url,source_locale)
 VALUES(905,'manual',?,?,?,'https://vendor.example/notes','en-US')`, version, version, body).Error)
	}
	svc := &catalog.PublicService{Store: st}
	count, err := st.RefreshPackagePageStates(ctx, 100)
	require.NoError(t, err)
	require.Equal(t, 1, count)

	page, err := svc.Sitemap(ctx, "apps", 1, 100)
	require.NoError(t, err)
	require.Len(t, page.Records, 1)
	var english publicapi.SitemapLocale
	for _, locale := range *page.Records[0].Locales {
		if locale.Locale == "en-US" {
			english = locale
		}
	}
	require.False(t, english.Pages.Versions.InSitemap, "page 1's notes are thin")
	require.Nil(t, english.VersionsPages, "paginated ?page=2+ URLs are omitted from XML sitemaps")

	first, err := svc.ReleasePage(ctx, "cask", "thin-first-versions", "en-US", 1, seo.VersionsPageSize, false)
	require.NoError(t, err)
	require.Equal(t, "noindex, follow", string(first.Indexing.Robots))
	require.False(t, first.Indexing.InSitemap)
	require.Equal(t, "thin_notes_page", string(first.Indexing.Reason))
	second, err := svc.ReleasePage(ctx, "cask", "thin-first-versions", "en-US", 2, seo.VersionsPageSize, false)
	require.NoError(t, err)
	require.Equal(t, "noindex, follow", string(second.Indexing.Robots))
	require.Equal(t, seo.ReasonPaginatedVersions, string(second.Indexing.Reason))
	require.False(t, second.Indexing.Announce)
	require.False(t, second.Indexing.InSitemap, "paginated ?page=2+ URLs stay noindex and out of XML sitemaps")
}

// While the global versions sitemap is off, the approved pilot's English pages stay listed in both the
// sitemap snapshot and the release page the app requests; every other app keeps the global switch off.
func TestVersionsPilotDecisionMatchesTheSitemap(t *testing.T) {
	st := testutil.NewSEOStore(t)
	ctx := context.Background()
	for id, token := range map[int]string{906: "dotnet-sdk", 907: "visual-studio-code"} {
		require.NoError(t, st.DB.Exec(`INSERT INTO packages(id,kind,token,full_token,tap,name,version,version_base,raw,raw_hash,desc_en,installs_30d,rank_30d)
 VALUES(?,'cask',?,?,'homebrew/cask',?,'3','3','{}','fixture','Useful fixture application',50,1)`, id, token, token, token).Error)
		require.NoError(t, st.DB.Exec(`INSERT INTO package_i18n(package_id,locale,source_locale,summary,description,status,source_hash,source)
 VALUES(?,'en-US','en-US','Useful fixture application','Complete fixture description','source',repeat('a',64),'rule')`, id).Error)
		notes := strings.Repeat("Improved sync reliability for large libraries. ", 4)
		for _, version := range []string{"1", "2", "3"} {
			require.NoError(t, st.DB.Exec(`INSERT INTO package_versions(package_id,version,version_base) VALUES(?,?,?)`, id, version, version).Error)
			require.NoError(t, st.DB.Exec(`INSERT INTO releases(package_id,source,source_key,version,body_markdown,source_url,source_locale)
 VALUES(?,'manual',?,?,?,'https://vendor.example/notes','en-US')`, id, version, version, notes).Error)
		}
	}
	count, err := st.RefreshPackagePageStates(ctx, 100)
	require.NoError(t, err)
	require.Equal(t, 2, count)

	svc := &catalog.PublicService{Store: st}
	page, err := svc.Sitemap(ctx, "apps", 1, 100)
	require.NoError(t, err)
	versionsListed := func(token, locale string) bool {
		t.Helper()
		for _, record := range page.Records {
			if record.Token != token {
				continue
			}
			for _, entry := range *record.Locales {
				if string(entry.Locale) == locale {
					return entry.Pages.Versions.InSitemap
				}
			}
		}
		t.Fatalf("%s/%s is missing from the sitemap", token, locale)
		return false
	}
	require.True(t, versionsListed("dotnet-sdk", "en-US"), "the pilot lists its English versions page")
	require.False(t, versionsListed("dotnet-sdk", "zh-CN"), "the pilot is English-only")
	require.False(t, versionsListed("visual-studio-code", "en-US"), "the global switch stays off for other apps")

	pilot, err := svc.ReleasePage(ctx, "cask", "dotnet-sdk", "en-US", 1, seo.VersionsPageSize, false)
	require.NoError(t, err)
	require.True(t, pilot.Indexing.InSitemap, "the release page reports the URL the sitemap lists")
	other, err := svc.ReleasePage(ctx, "cask", "visual-studio-code", "en-US", 1, seo.VersionsPageSize, false)
	require.NoError(t, err)
	require.False(t, other.Indexing.InSitemap)
}

func TestSitemapCacheFollowsFontSwitchOffOnOff(t *testing.T) {
	st := testutil.NewFactsStore(t)
	ctx := context.Background()
	require.NoError(t, st.DB.Exec(`INSERT INTO packages(kind,token,full_token,name,version,desc_en,source_locale,installs_30d,rank_30d,is_font,tap,version_base,raw,raw_hash)
 VALUES ('cask','font-switch','font-switch','Font Switch','1','A font','en-US',0,NULL,true,'homebrew/cask','1','{}','fixture')`).Error)
	svc := &catalog.PublicService{Store: st, Cache: cache.Redis{Client: st.Redis}}
	setFonts := func(enabled bool) {
		t.Helper()
		require.NoError(t, st.DB.Exec(`UPDATE seo_settings SET settings=settings || jsonb_build_object('pages', COALESCE(settings->'pages','{}'::jsonb) || jsonb_build_object('fontsSitemap', ?::boolean)) WHERE id=true`, enabled).Error)
		require.NoError(t, store.QueueCacheInvalidation(ctx, st.DB, "font-switch-test", "c:pkg:sitemap:*"))
		require.NoError(t, st.DispatchCacheInvalidations(ctx))
		require.NoError(t, cache.Invalidate(ctx, st.Redis, []string{"c:pkg:sitemap:*"}))
	}
	read := func(want bool) {
		t.Helper()
		page, err := svc.Sitemap(ctx, "fonts", 1, 100)
		require.NoError(t, err)
		require.Equal(t, want, len(page.Records) == 1)
	}
	setFonts(false)
	read(false)
	setFonts(true)
	read(true)
	setFonts(false)
	read(false)
}
