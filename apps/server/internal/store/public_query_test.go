package store

import (
	"testing"

	"github.com/stretchr/testify/require"
)

func TestPackageViewsExcludeUnusedTOASTColumns(t *testing.T) {
	require.NotContains(t, packageView, "to_jsonb(p)", "packageView must not serialize full packages rows including raw and search_content")
	require.NotContains(t, packageView, "search_content")
	require.NotContains(t, packageView, "search_vector")

	require.NotContains(t, packageSummaryView, "to_jsonb(p)")
	require.NotContains(t, packageSummaryView, "p.dependencies", "summary view must omit ~18 KB/row dependencies JSONB")
	require.NotContains(t, packageSummaryView, "p.artifacts")
	require.NotContains(t, packageSummaryView, "p.conflicts_with")
	require.NotContains(t, packageSummaryView, "p.raw")
	require.NotContains(t, packageSummaryView, "search_content")
}
