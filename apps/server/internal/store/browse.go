package store

import (
	"context"
	"slices"
	"strings"
	"unicode"

	"github.com/opennavo/opennavo/server/gen/publicapi"
	"github.com/opennavo/opennavo/server/internal/domain"
	"github.com/opennavo/opennavo/server/internal/seo"
	"golang.org/x/text/unicode/norm"
)

const BrowsePageSize = 300

func browseFold(name string) string {
	return strings.Map(func(r rune) rune {
		if unicode.Is(unicode.Mn, r) {
			return -1
		}
		return r
	}, strings.ToLower(norm.NFKD.String(name)))
}
func BrowseBucket(displayName string) string {
	for _, r := range browseFold(displayName) {
		switch {
		case r >= 'a' && r <= 'z':
			return string(r)
		case r >= '0' && r <= '9':
			return "0-9"
		case unicode.IsLetter(r):
			return "other"
		}
	}
	return "other"
}

type BrowseDirectory struct {
	Buckets []publicapi.BrowseBucket          `json:"buckets"`
	Groups  map[string][]publicapi.BrowseItem `json:"groups"`
}

func (s *Store) Browse(ctx context.Context, kind, bucket, locale string, page int, policy seo.Policy) (publicapi.BrowsePage, error) {
	directory, err := s.BrowseDirectory(ctx, kind, locale, policy)
	if err != nil {
		return publicapi.BrowsePage{}, err
	}
	return directory.Page(bucket, page)
}

// Cache this compact directory once per kind/locale, rather than rebuilding the
// full catalog for every independently crawled letter and page.
func (s *Store) BrowseDirectory(ctx context.Context, kind, locale string, policy seo.Policy) (BrowseDirectory, error) {
	directories, err := s.BrowseDirectories(ctx, kind, []string{locale}, policy)
	return directories[locale], err
}

// BrowseDirectories builds the directory of several languages from one read of the catalog's index facts,
// the expensive part, which does not depend on the language. Only display names are read per language.
func (s *Store) BrowseDirectories(ctx context.Context, kind string, locales []string, policy seo.Policy) (map[string]BrowseDirectory, error) {
	out := map[string]BrowseDirectory{}
	condition := "NOT COALESCE(m.hidden,false) AND NOT COALESCE(m.private,false) AND NOT p.is_font"
	if kind == "fonts" {
		condition = "NOT COALESCE(m.hidden,false) AND NOT COALESCE(m.private,false) AND p.is_font"
	}
	rows, err := s.indexRowsQuery(ctx, indexOverviewSelect, condition, "ORDER BY p.id")
	if err != nil {
		return out, err
	}
	if len(locales) == 0 {
		return out, nil
	}
	var localized []struct {
		PackageID   int64
		Locale      string
		DisplayName string
	}
	if len(rows) > 0 {
		if err := s.DB.WithContext(ctx).Raw(`SELECT t.package_id,t.locale,t.display_name FROM package_i18n t JOIN packages p ON p.id=t.package_id LEFT JOIN package_meta m ON m.package_id=p.id WHERE p.kind IN('cask','link') AND p.removed_at IS NULL AND ` + condition + ` AND NULLIF(t.display_name,'') IS NOT NULL`).Scan(&localized).Error; err != nil {
			return out, err
		}
	}
	byPkgLocale := make(map[int64]map[string]string, len(rows))
	for _, entry := range localized {
		m := byPkgLocale[entry.PackageID]
		if m == nil {
			m = map[string]string{}
			byPkgLocale[entry.PackageID] = m
		}
		m[entry.Locale] = entry.DisplayName
	}
	for _, locale := range locales {
		byID := make(map[int64]string, len(rows))
		for _, row := range rows {
			name := row.Name
			if m := byPkgLocale[row.ID]; m != nil {
				// Match publicLocaleOrder: requested -> en-US -> source_locale -> p.name.
				if v, ok := m[locale]; ok && v != "" {
					name = v
				} else if v, ok := m["en-US"]; ok && v != "" {
					name = v
				} else if v, ok := m[row.SourceLocale]; ok && v != "" {
					name = v
				}
			}
			byID[row.ID] = name
		}
		out[locale] = browseDirectory(rows, byID, locale, policy)
	}
	return out, nil
}

func browseDirectory(rows []IndexRow, names map[int64]string, locale string, policy seo.Policy) BrowseDirectory {
	out := BrowseDirectory{Buckets: []publicapi.BrowseBucket{}, Groups: map[string][]publicapi.BrowseItem{}}
	groups := out.Groups
	for _, row := range rows {
		// A directory remains navigable even when its font detail pages are noindex.
		// English keeps low-install apps browseable while non-English follows DecidePage's indexability.
		facts := row.Facts()
		facts.IsFont = false
		if !seo.DecisionRobots(seo.DecidePage(facts, seo.PageRef{Kind: seo.PageOverview, Locale: locale, Page: 1}, policy).Robots).Index {
			continue
		}
		name := names[row.ID]
		key := BrowseBucket(name)
		groups[key] = append(groups[key], publicapi.BrowseItem{Token: row.Token, DisplayName: name})
	}
	keys := []string{"0-9"}
	for r := 'a'; r <= 'z'; r++ {
		keys = append(keys, string(r))
	}
	keys = append(keys, "other")
	for _, key := range keys {
		count := len(groups[key])
		if count > 0 {
			out.Buckets = append(out.Buckets, publicapi.BrowseBucket{Key: key, Count: count, Pages: (count + BrowsePageSize - 1) / BrowsePageSize})
		}
	}
	for _, items := range groups {
		slices.SortFunc(items, func(a, b publicapi.BrowseItem) int {
			if n := strings.Compare(browseFold(a.DisplayName), browseFold(b.DisplayName)); n != 0 {
				return n
			}
			return strings.Compare(a.Token, b.Token)
		})
	}
	return out
}

// HasBrowsePage reports whether a bucket page exists in this listing of buckets.
func HasBrowsePage(buckets []publicapi.BrowseBucket, bucket string, page int) bool {
	for _, b := range buckets {
		if b.Key == bucket {
			return page >= 1 && page <= b.Pages
		}
	}
	return false
}

func (directory BrowseDirectory) Page(bucket string, page int) (publicapi.BrowsePage, error) {
	out := publicapi.BrowsePage{Buckets: directory.Buckets, Items: []publicapi.BrowseItem{}}
	if bucket == "" {
		return out, nil
	}
	items := directory.Groups[bucket]
	if page < 1 || page > (len(items)+BrowsePageSize-1)/BrowsePageSize {
		return out, &domain.AppError{Code: domain.CodeNotFound, HTTPStatus: 404}
	}
	start := (page - 1) * BrowsePageSize
	out.Items = items[start:min(len(items), start+BrowsePageSize)]
	return out, nil
}

func (s *Store) PackageCollections(ctx context.Context, id int64, locale string) ([]publicapi.PackageCollectionRef, error) {
	rows := []publicapi.PackageCollectionRef{}
	err := s.DB.WithContext(ctx).Raw(`SELECT c.slug,COALESCE(NULLIF(i.title,''),c.slug) AS title FROM collections c JOIN collection_items ci ON ci.collection_id=c.id
 LEFT JOIN LATERAL(SELECT t.title FROM collection_i18n t CROSS JOIN(SELECT ?::text requested) lang WHERE t.collection_id=c.id AND NULLIF(t.title,'') IS NOT NULL AND t.locale IN(lang.requested,c.source_locale,'en-US') ORDER BY `+publicLocaleOrder+` LIMIT 1)i ON true
 WHERE ci.package_id=? AND c.status IN ('scheduled','published') AND (c.publish_at IS NULL OR c.publish_at<=now()) AND (c.unpublish_at IS NULL OR c.unpublish_at>now()) ORDER BY c.sort,c.slug`, locale, id).Scan(&rows).Error
	return rows, err
}
