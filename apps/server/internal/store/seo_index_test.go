package store

import (
	"testing"

	"github.com/opennavo/opennavo/server/internal/seo"
	"github.com/stretchr/testify/require"
)

func TestIndexFactsCarryFontAndPopularity(t *testing.T) {
	row := IndexRow{IsFont: true, Rank30d: 500, Installs30d: 50}
	f := row.Facts()
	require.True(t, f.IsFont)
	require.True(t, (IndexRow{Token: "font-example"}).Facts().IsFont)
	require.Equal(t, 500, f.Rank30d)
	require.Equal(t, 50, f.Installs30d)
	require.False(t, (IndexRow{Description: "\n\t\r \u00a0\u202f"}).Facts().HasSubstantiveContent)
	require.Contains(t, indexOverviewColumns, `\00A0`)
	require.Contains(t, indexOverviewColumns, `\202F`)
}

func TestSitemapSettingsDefaultsAndStoredOverrides(t *testing.T) {
	for _, raw := range []string{"", `{"pages":{"indexPolicy":{"mode":"shadow"}}}`} {
		s, err := DecodeSEOSettings([]byte(raw))
		require.NoError(t, err)
		require.Equal(t, seo.DefaultSitemapMinInstalls, s.Pages.SitemapMinInstalls)
		require.Equal(t, seo.DefaultSitemapNonEnglishTopN, s.Pages.SitemapNonEnglishTopN)
	}
	s, err := DecodeSEOSettings([]byte(`{"pages":{"sitemapMinInstalls":80,"sitemapNonEnglishTopN":250}}`))
	require.NoError(t, err)
	require.Equal(t, 80, s.Pages.SitemapMinInstalls)
	require.Equal(t, 250, s.Pages.SitemapNonEnglishTopN)
}

func TestBrowseDoesNotApplySitemapPopularityOrHideFonts(t *testing.T) {
	rows := []IndexRow{
		{ID: 1, Token: "low-installs", Version: "1", Summary: "Low install tool", SourceLocale: "en-US", PublishedLocales: []string{"en-US", "pt-BR"}, ReadyLocales: []string{"en-US", "pt-BR"}, Installs30d: 10, Rank30d: 900},
		{ID: 2, Token: "font-example", IsFont: true, Version: "1", Summary: "Example font", SourceLocale: "en-US", PublishedLocales: []string{"en-US", "pt-BR"}, ReadyLocales: []string{"en-US", "pt-BR"}},
		{ID: 3, Token: "top-app", Version: "1", Summary: "Popular tool", SourceLocale: "en-US", PublishedLocales: []string{"en-US", "pt-BR"}, ReadyLocales: []string{"en-US", "pt-BR"}, Installs30d: 500, Rank30d: 10},
	}
	names := map[int64]string{1: "Low installs", 2: "Example font", 3: "Top app"}
	enShadow := browseDirectory(rows, names, "en-US", seo.Policy{})
	require.Len(t, enShadow.Groups["l"], 1)
	require.Len(t, enShadow.Groups["e"], 1)
	require.Len(t, enShadow.Groups["t"], 1)

	enforced := seo.Policy{Mode: "enforce", Scope: "all", TranslationMode: "enforce", OpenLocales: []string{"en-US", "pt-BR"}}
	enEnforced := browseDirectory(rows, names, "en-US", enforced)
	require.Len(t, enEnforced.Groups["l"], 1, "English keeps low-install indexable apps browseable")
	require.Len(t, enEnforced.Groups["t"], 1)

	ptEnforced := browseDirectory(rows, names, "pt-BR", enforced)
	require.Empty(t, ptEnforced.Groups["l"], "Non-English browse omits below-rank noindex translations")
	require.Len(t, ptEnforced.Groups["t"], 1, "Non-English browse keeps Top-500 apps")
}
