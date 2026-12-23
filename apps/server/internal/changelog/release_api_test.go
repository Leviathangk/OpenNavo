package changelog

import (
	"context"
	"io"
	"net/http"
	"strings"
	"testing"
	"time"

	"github.com/stretchr/testify/require"
)

const securePipesFixture = `{
  "status": "success",
  "release": {
    "id": "6cb69d70-992f-4686-bbd0-e1c4cf75f945",
    "version": "2.0.20",
    "buildNumber": 20020,
    "channel": "stable",
    "edition": "free",
    "platform": "macos",
    "architecture": "universal",
    "releaseNotes": "- Added optional reconnection after recognized Remote Desktop error dialogs close.\n- Improved Remote Desktop tracking after sleep and wake.",
    "releaseNotesUrl": null,
    "published": true,
    "publishedAt": "2026-12-19T15:53:32.784Z"
  }
}`

func TestEmbeddedReleaseAPIRulesAreValidAndResolveOnlyOfficialCask(t *testing.T) {
	rules, err := ReleaseAPIRules()
	require.NoError(t, err)
	require.NotEmpty(t, rules)

	resolver := NewResolver("test")
	resolver.Client.Transport = roundTrip(func(*http.Request) (*http.Response, error) {
		t.Fatal("resolve must not request upstream")
		return nil, nil
	})
	sources, stats, err := resolver.Resolve(context.Background(), Candidate{
		Kind:           "cask",
		Token:          "secure-pipes",
		Tap:            "homebrew/cask",
		RubySourcePath: "Casks/s/secure-pipes.rb",
	})
	require.NoError(t, err)
	require.Equal(t, true, stats["homebrew"])
	require.Equal(t, false, stats["github"])
	require.Equal(t, true, stats["releaseApi"])
	require.Len(t, sources, 2)
	require.Equal(t, "homebrew_commits", sources[0].Type)
	require.Equal(t, "release_api", sources[1].Type)
	require.Equal(t, releaseAPIPriority, sources[1].Priority)
	require.Equal(t, "https://secure-pipes.app/api/v1/releases/latest", sources[1].Config["url"])

	// Third-party taps with a colliding token must not inherit an official cask rule.
	thirdParty, ok := ReleaseAPISource(Candidate{Kind: "cask", Token: "secure-pipes", Tap: "someone/tap"})
	require.False(t, ok)
	require.Empty(t, thirdParty.Type)
}

func TestReleaseAPIFetchSecurePipesPayloadAndCaching(t *testing.T) {
	source, ok := ReleaseAPISource(Candidate{Kind: "cask", Token: "secure-pipes", Tap: "homebrew/cask"})
	require.True(t, ok)

	status := http.StatusOK
	body := securePipesFixture
	etag := `"sp-2020"`
	lastMod := "Sat, 19 Dec 2026 15:53:32 GMT"
	requests := 0
	fetcher := NewFetcher("opennavo-test")
	fetcher.HTTP.TokenProvider = func(context.Context) (string, error) {
		t.Fatal("release_api must never request a GitHub token")
		return "secret-pat", nil
	}
	fetcher.HTTP.Client = &http.Client{Transport: roundTrip(func(r *http.Request) (*http.Response, error) {
		requests++
		require.Equal(t, "https://secure-pipes.app/api/v1/releases/latest", r.URL.String())
		require.Equal(t, "application/json", r.Header.Get("Accept"))
		require.Empty(t, r.Header.Get("Authorization"))
		if requests == 2 {
			require.Equal(t, etag, r.Header.Get("If-None-Match"))
			require.Equal(t, lastMod, r.Header.Get("If-Modified-Since"))
		}
		resp := reply(status, body)
		resp.Header.Set("ETag", etag)
		resp.Header.Set("Last-Modified", lastMod)
		return resp, nil
	})}

	// First fetch parses version, normalized notes, publishedAt, and fallback sourceUrl.
	result, err := fetcher.Fetch(context.Background(), Candidate{Kind: "cask", Token: "secure-pipes"}, FetchSource{
		Type:   "release_api",
		Config: source.Config,
	})
	require.NoError(t, err)
	require.False(t, result.NotModified)
	require.Equal(t, etag, result.ETag)
	require.Equal(t, lastMod, result.LastModified)
	require.NotEmpty(t, result.ContentHash)
	require.Len(t, result.Releases, 1)
	rel := result.Releases[0]
	require.Equal(t, "2.0.20", rel.Tag)
	require.Equal(t, "2.0.20", rel.Version)
	require.Equal(t, "https://secure-pipes.app/", rel.SourceURL)
	require.Equal(t, "en-US", rel.SourceLocale)
	require.False(t, rel.Prerelease)
	require.Contains(t, rel.Body, "Added optional reconnection")
	require.NotEmpty(t, rel.BodyHash)
	require.NotNil(t, rel.PublishedAt)
	require.Equal(t, time.Date(2026, 12, 19, 15, 53, 32, 784000000, time.UTC), *rel.PublishedAt)

	// Conditional 304 preserves validators without rewriting releases.
	status = http.StatusNotModified
	body = ""
	result304, err := fetcher.Fetch(context.Background(), Candidate{Kind: "cask", Token: "secure-pipes"}, FetchSource{
		Type:         "release_api",
		Config:       source.Config,
		ETag:         result.ETag,
		LastModified: result.LastModified,
		ContentHash:  result.ContentHash,
	})
	require.NoError(t, err)
	require.True(t, result304.NotModified)
	require.Equal(t, etag, result304.ETag)
	require.Equal(t, lastMod, result304.LastModified)
	require.Empty(t, result304.Releases)

	// Identical normalized release content under a fresh 200 short-circuits via ContentHash.
	status = http.StatusOK
	body = strings.Replace(securePipesFixture, `"status": "success"`, `"status": "success", "requestId": "volatile-123"`, 1)
	resultUnchanged, err := fetcher.Fetch(context.Background(), Candidate{Kind: "cask", Token: "secure-pipes"}, FetchSource{
		Type:        "release_api",
		Config:      source.Config,
		ContentHash: result.ContentHash,
	})
	require.NoError(t, err)
	require.True(t, resultUnchanged.NotModified)
	require.Nil(t, resultUnchanged.Releases)
}

func TestReleaseAPIFetchArrayFiltersAndSanitization(t *testing.T) {
	payload := `{
	  "releases": [
	    {"version": "v3.1.0", "notes": "<script>alert(1)</script>- Highlight **one**", "title": "Release 3.1", "publishedAt": "2026-12-20T10:00:00Z", "notesUrl": "https://vendor.example/notes/3.1.0", "platform": "macos", "draft": false, "prerelease": false},
	    {"version": "3.1", "notes": "duplicate version should be skipped", "platform": "macos", "draft": false, "prerelease": false},
	    {"version": "3.2.0", "notes": "draft skipped", "platform": "macos", "draft": true, "prerelease": false},
	    {"version": "3.3.0", "notes": "wrong platform", "platform": "windows", "draft": false, "prerelease": false},
	    {"version": "3.4.0", "notes": "preview notes", "notesUrl": "javascript:alert(1)", "platform": "macos", "draft": false, "prerelease": true}
	  ]
	}`
	fetcher := NewFetcher("opennavo-test")
	fetcher.HTTP.Client = &http.Client{Transport: roundTrip(func(*http.Request) (*http.Response, error) {
		return reply(http.StatusOK, payload), nil
	})}
	cfg := map[string]any{
		"url":             "https://vendor.example/api/releases",
		"itemsPath":       "releases",
		"versionPath":     "version",
		"notesPath":       "notes",
		"titlePath":       "title",
		"publishedAtPath": "publishedAt",
		"sourceUrlPath":   "notesUrl",
		"sourceUrl":       "https://vendor.example/changelog",
		"draftPath":       "draft",
		"prereleasePath":  "prerelease",
		"match":           map[string]any{"platform": "macos"},
	}
	result, err := fetcher.Fetch(context.Background(), Candidate{Kind: "cask", Token: "vendor"}, FetchSource{
		Type:   "release_api",
		Config: cfg,
	})
	require.NoError(t, err)
	require.Len(t, result.Releases, 2)
	require.Equal(t, "3.1.0", result.Releases[0].Version)
	require.Equal(t, "Release 3.1", result.Releases[0].Title)
	require.Equal(t, "https://vendor.example/notes/3.1.0", result.Releases[0].SourceURL)
	require.NotContains(t, result.Releases[0].Body, "<script>")
	require.Contains(t, result.Releases[0].Body, "Highlight **one**")
	require.Equal(t, "3.4.0-prerelease", result.Releases[1].Version)
	require.True(t, result.Releases[1].Prerelease)
	require.Equal(t, "https://vendor.example/changelog", result.Releases[1].SourceURL, "unsafe sourceUrlPath falls back to configured sourceUrl")
}

func TestReleaseAPISecurityAndSourceURLRedaction(t *testing.T) {
	require.Equal(t, "https://secure-pipes.app/api/v1/releases/latest", SourceURL("release_api", map[string]any{
		"url": "https://secure-pipes.app/api/v1/releases/latest?token=secret",
	}))
	require.Empty(t, SourceURL("release_api", map[string]any{"url": "http://secure-pipes.app/api"}))
	require.Empty(t, SourceURL("release_api", map[string]any{"url": "https://api.github.com/repos/a/b/releases"}))
	require.Empty(t, SourceURL("release_api", map[string]any{"url": "https://127.0.0.1/api"}))

	for _, bad := range []map[string]any{
		{"url": "http://example.com/latest", "versionPath": "v", "notesPath": "n"},
		{"url": "https://api.github.com/repos/a/b/releases", "versionPath": "v", "notesPath": "n"},
		{"url": "https://127.0.0.1/latest", "versionPath": "v", "notesPath": "n"},
		{"url": "https://example.com/latest", "versionPath": "", "notesPath": "n"},
		{"url": "https://example.com/latest", "versionPath": "v", "notesPath": "n", "unknown": true},
		{"url": "https://example.com/latest", "versionPath": "v", "notesPath": "n", "sourceUrl": "http://example.com"},
	} {
		_, err := ParseReleaseAPIConfig(bad)
		require.Error(t, err, "%#v", bad)
	}

	// Unsafe redirect (plaintext or api.github.com) is blocked.
	for _, location := range []string{"http://secure-pipes.app/api", "https://api.github.com/repos/a/b/releases", "https://169.254.169.254/latest"} {
		fetcher := NewFetcher("opennavo-test")
		fetcher.HTTP.Client = &http.Client{Transport: roundTrip(func(r *http.Request) (*http.Response, error) {
			if r.URL.Host == "secure-pipes.app" {
				resp := reply(http.StatusFound, "")
				resp.Header.Set("Location", location)
				return resp, nil
			}
			t.Fatalf("must not follow unsafe redirect to %s", r.URL.String())
			return nil, nil
		})}
		_, err := fetcher.Fetch(context.Background(), Candidate{Kind: "cask", Token: "secure-pipes"}, FetchSource{
			Type:   "release_api",
			Config: map[string]any{"url": "https://secure-pipes.app/api/v1/releases/latest", "versionPath": "release.version", "notesPath": "release.releaseNotes"},
		})
		require.Error(t, err, location)
	}

	// Oversized response body is rejected.
	fetcher := NewFetcher("opennavo-test")
	fetcher.HTTP.Client = &http.Client{Transport: roundTrip(func(*http.Request) (*http.Response, error) {
		return &http.Response{
			StatusCode: http.StatusOK,
			Header:     http.Header{},
			Body:       io.NopCloser(strings.NewReader(strings.Repeat("a", releaseAPIMaxBody+10))),
		}, nil
	})}
	_, err := fetcher.Fetch(context.Background(), Candidate{Kind: "cask", Token: "secure-pipes"}, FetchSource{
		Type:   "release_api",
		Config: map[string]any{"url": "https://secure-pipes.app/api/v1/releases/latest", "versionPath": "release.version", "notesPath": "release.releaseNotes"},
	})
	require.Error(t, err)
	category, _ := Failure(err)
	require.Equal(t, "response_too_large", category)

	// Oversized version strings (raw > 256 runes or normalized > 128 runes, including -prerelease)
	// are skipped instead of bloating releases.version or colliding on truncated source_key.
	overLongA := "1.0." + strings.Repeat("9", 130) + "a"
	overLongB := "1.0." + strings.Repeat("9", 130) + "b"
	overPrerelease := "1.0." + strings.Repeat("1", releaseAPIVersionMaxRunes-6)
	rawTooLong := "v" + strings.Repeat("0", releaseAPIRawVerMaxRunes+10) + ".1.0"
	boundedPayload := `{"releases":[` +
		`{"version":"` + overLongA + `","notes":"too long a"},` +
		`{"version":"` + overLongB + `","notes":"too long b"},` +
		`{"version":"` + overPrerelease + `","notes":"exceeds cap with prerelease suffix","prerelease":true},` +
		`{"version":"` + rawTooLong + `","notes":"raw exceeds cap"},` +
		`{"version":"2.5.1","notes":"valid version"}` +
		`]}`
	verFetcher := NewFetcher("opennavo-test")
	verFetcher.HTTP.Client = &http.Client{Transport: roundTrip(func(*http.Request) (*http.Response, error) {
		return reply(http.StatusOK, boundedPayload), nil
	})}
	verRes, err := verFetcher.Fetch(context.Background(), Candidate{Kind: "cask", Token: "vendor"}, FetchSource{
		Type: "release_api",
		Config: map[string]any{
			"url":            "https://vendor.example/api/releases",
			"itemsPath":      "releases",
			"versionPath":    "version",
			"notesPath":      "notes",
			"prereleasePath": "prerelease",
		},
	})
	require.NoError(t, err)
	require.Len(t, verRes.Releases, 1)
	require.Equal(t, "2.5.1", verRes.Releases[0].Version)
	require.Equal(t, "2.5.1", verRes.Releases[0].Tag)
}
