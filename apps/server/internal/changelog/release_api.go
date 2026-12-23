package changelog

import (
	"bytes"
	"context"
	"crypto/sha256"
	_ "embed"
	"encoding/hex"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"net/url"
	"strconv"
	"strings"
	"sync"
	"time"
	"unicode/utf8"

	"github.com/opennavo/opennavo/server/internal/domain"
	"github.com/opennavo/opennavo/server/internal/i18n"
)

//go:embed data/release-api-sources.json
var releaseAPISourcesData []byte

const (
	releaseAPIMaxBody         = 2 << 20 // Official release metadata JSON cap (matches updatefeeds metadata limit).
	releaseAPIMaxItems        = 500     // Bound array endpoints to the same cap as GitHub Releases backfill.
	releaseAPIMaxPathLen      = 256
	releaseAPIMaxPathDepth    = 16
	releaseAPIMaxMatch        = 8
	releaseAPIRawVerMaxRunes  = 256 // Bound raw version strings before normalization.
	releaseAPIVersionMaxRunes = 128 // Keep Version well below source_key's 255-char limit so Tag and Version never diverge or collide.
	releaseAPIPriority        = 25
)

// ReleaseAPIConfig is a declarative, non-executable JSON extraction rule for a developer's
// official release API. No code, custom headers, credentials, or arbitrary expressions are allowed.
type ReleaseAPIConfig struct {
	URL             string            `json:"url"`
	ItemsPath       string            `json:"itemsPath,omitempty"`
	Match           map[string]string `json:"match,omitempty"`
	VersionPath     string            `json:"versionPath"`
	NotesPath       string            `json:"notesPath"`
	TitlePath       string            `json:"titlePath,omitempty"`
	PublishedAtPath string            `json:"publishedAtPath,omitempty"`
	SourceURLPath   string            `json:"sourceUrlPath,omitempty"`
	SourceURL       string            `json:"sourceUrl,omitempty"`
	PrereleasePath  string            `json:"prereleasePath,omitempty"`
	DraftPath       string            `json:"draftPath,omitempty"`
	PublishedPath   string            `json:"publishedPath,omitempty"`
	SourceLocale    string            `json:"sourceLocale,omitempty"`
}

// ReleaseAPIRule binds one official release API config to a catalog package identity.
type ReleaseAPIRule struct {
	Kind   string           `json:"kind"`
	Token  string           `json:"token"`
	Config ReleaseAPIConfig `json:"config"`
}

var (
	releaseAPIRulesOnce sync.Once
	releaseAPIRulesList []ReleaseAPIRule
	releaseAPIRulesMap  map[string]ReleaseAPIRule
	releaseAPIRulesErr  error
)

func loadReleaseAPIRules() ([]ReleaseAPIRule, map[string]ReleaseAPIRule, error) {
	releaseAPIRulesOnce.Do(func() {
		var rules []ReleaseAPIRule
		decoder := json.NewDecoder(bytes.NewReader(releaseAPISourcesData))
		decoder.DisallowUnknownFields()
		if err := decoder.Decode(&rules); err != nil {
			releaseAPIRulesErr = err
			return
		}
		byKey := make(map[string]ReleaseAPIRule, len(rules))
		for _, rule := range rules {
			if err := rule.Validate(); err != nil {
				releaseAPIRulesErr = err
				return
			}
			key := rule.Kind + ":" + rule.Token
			if _, dup := byKey[key]; dup {
				releaseAPIRulesErr = errors.New("duplicate release_api rule: " + key)
				return
			}
			byKey[key] = rule
		}
		releaseAPIRulesList = rules
		releaseAPIRulesMap = byKey
	})
	return releaseAPIRulesList, releaseAPIRulesMap, releaseAPIRulesErr
}

// ReleaseAPIRules returns all embedded, validated official release API rules.
func ReleaseAPIRules() ([]ReleaseAPIRule, error) {
	rules, _, err := loadReleaseAPIRules()
	if err != nil {
		return nil, err
	}
	out := make([]ReleaseAPIRule, len(rules))
	copy(out, rules)
	return out, nil
}

// Validate checks a declarative rule binding.
func (r ReleaseAPIRule) Validate() error {
	if r.Kind != "cask" && r.Kind != "link" {
		return errors.New("unsupported release_api package kind")
	}
	if !domain.ValidLinkToken(r.Token) {
		return errors.New("invalid release_api token")
	}
	return r.Config.Validate()
}

// Validate enforces public HTTPS URLs, bounded dot-paths, and non-GitHub API targets.
func (c ReleaseAPIConfig) Validate() error {
	if !validReleaseAPIURL(c.URL) {
		return &Error{Kind: "invalid_source_config"}
	}
	if c.SourceURL != "" && !domain.LinkHTTPS(c.SourceURL) {
		return &Error{Kind: "invalid_source_config"}
	}
	if c.SourceLocale != "" && !i18n.Valid(c.SourceLocale) {
		return &Error{Kind: "invalid_source_config"}
	}
	if !validJSONPath(c.VersionPath) || !validJSONPath(c.NotesPath) {
		return &Error{Kind: "invalid_source_config"}
	}
	for _, optional := range []string{
		c.ItemsPath, c.TitlePath, c.PublishedAtPath, c.SourceURLPath,
		c.PrereleasePath, c.DraftPath, c.PublishedPath,
	} {
		if optional != "" && !validJSONPath(optional) {
			return &Error{Kind: "invalid_source_config"}
		}
	}
	if len(c.Match) > releaseAPIMaxMatch {
		return &Error{Kind: "invalid_source_config"}
	}
	for key, value := range c.Match {
		if !validJSONPath(key) || len(value) > releaseAPIMaxPathLen || strings.ContainsAny(value, "\r\n\x00") {
			return &Error{Kind: "invalid_source_config"}
		}
	}
	return nil
}

func (c ReleaseAPIConfig) effectiveLocale() string {
	if c.SourceLocale != "" {
		return c.SourceLocale
	}
	return "en-US"
}

// ConfigMap serializes a validated config into the JSON object form stored in changelog_sources.config.
func (c ReleaseAPIConfig) ConfigMap() (map[string]any, error) {
	raw, err := json.Marshal(c)
	if err != nil {
		return nil, err
	}
	var out map[string]any
	if err := json.Unmarshal(raw, &out); err != nil {
		return nil, err
	}
	return out, nil
}

// ParseReleaseAPIConfig decodes and validates a stored changelog_sources.config object.
func ParseReleaseAPIConfig(raw map[string]any) (ReleaseAPIConfig, error) {
	if raw == nil {
		return ReleaseAPIConfig{}, &Error{Kind: "invalid_source_config"}
	}
	encoded, err := json.Marshal(raw)
	if err != nil {
		return ReleaseAPIConfig{}, &Error{Kind: "invalid_source_config", Cause: err}
	}
	var cfg ReleaseAPIConfig
	decoder := json.NewDecoder(bytes.NewReader(encoded))
	decoder.DisallowUnknownFields()
	if err := decoder.Decode(&cfg); err != nil {
		return ReleaseAPIConfig{}, &Error{Kind: "invalid_source_config", Cause: err}
	}
	if err := cfg.Validate(); err != nil {
		return ReleaseAPIConfig{}, err
	}
	return cfg, nil
}

// ReleaseAPISource returns the configured official release API source for a package, if any.
// Official cask rules apply only to the official Homebrew tap so third-party taps cannot collide.
func ReleaseAPISource(p Candidate) (Source, bool) {
	if p.Kind == "cask" && p.Tap != "" && !strings.HasPrefix(p.Tap, "homebrew/") {
		return Source{}, false
	}
	_, byKey, err := loadReleaseAPIRules()
	if err != nil {
		return Source{}, false
	}
	rule, ok := byKey[p.Kind+":"+p.Token]
	if !ok {
		return Source{}, false
	}
	cfgMap, err := rule.Config.ConfigMap()
	if err != nil {
		return Source{}, false
	}
	return Source{Type: "release_api", Priority: releaseAPIPriority, Config: cfgMap}, true
}

func validReleaseAPIURL(raw string) bool {
	if !domain.LinkHTTPS(raw) {
		return false
	}
	u, err := url.Parse(raw)
	if err != nil || strings.EqualFold(u.Hostname(), "api.github.com") {
		return false
	}
	return true
}

func validJSONPath(selector string) bool {
	if selector == "" || len(selector) > releaseAPIMaxPathLen || strings.ContainsAny(selector, "\r\n\x00") {
		return false
	}
	parts := strings.Split(selector, ".")
	if len(parts) > releaseAPIMaxPathDepth {
		return false
	}
	for _, part := range parts {
		if part == "" || strings.TrimSpace(part) != part {
			return false
		}
	}
	return true
}

func (f *Fetcher) releaseAPI(ctx context.Context, s FetchSource) (FetchResult, error) {
	out := FetchResult{Versions: []BrewVersion{}, Releases: []Release{}}
	cfg, err := ParseReleaseAPIConfig(s.Config)
	if err != nil {
		return out, err
	}
	headers := http.Header{"Accept": {"application/json"}}
	if s.ETag != "" {
		headers.Set("If-None-Match", s.ETag)
	}
	if s.LastModified != "" {
		headers.Set("If-Modified-Since", s.LastModified)
	}
	body, status, responseHeaders, err := f.readReleaseAPI(ctx, cfg.URL, releaseAPIMaxBody, headers)
	if err != nil {
		return out, err
	}
	if err := checkStatus(status, responseHeaders); err != nil {
		return out, err
	}
	out.ETag = responseHeaders.Get("ETag")
	out.LastModified = responseHeaders.Get("Last-Modified")
	if status == http.StatusNotModified {
		out.NotModified = true
		if out.ETag == "" {
			out.ETag = s.ETag
		}
		if out.LastModified == "" {
			out.LastModified = s.LastModified
		}
		return out, nil
	}
	releases, err := parseReleaseAPIBody(body, cfg)
	if err != nil {
		return out, err
	}
	hashPayload, err := json.Marshal(releases)
	if err != nil {
		return out, &Error{Kind: "invalid_json", Cause: err}
	}
	sum := sha256.Sum256(hashPayload)
	out.ContentHash = hex.EncodeToString(sum[:])
	if s.ContentHash != "" && s.ContentHash == out.ContentHash {
		out.NotModified = true
		out.Releases = nil
		return out, nil
	}
	out.Releases = releases
	return out, nil
}

// readReleaseAPI reads an official vendor JSON endpoint using the resolver's SSRF-safe transport
// without ever sending GitHub credentials. Redirects remain bounded to public HTTPS non-GitHub hosts.
func (f *Fetcher) readReleaseAPI(ctx context.Context, target string, maximum int64, headers http.Header) ([]byte, int, http.Header, error) {
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, target, nil)
	if err != nil {
		return nil, 0, nil, err
	}
	if !validReleaseAPIURL(req.URL.String()) {
		return nil, 0, nil, &Error{Kind: "invalid_source_config"}
	}
	for key, values := range headers {
		req.Header[key] = values
	}
	req.Header.Set("User-Agent", f.HTTP.UserAgent)
	client := *f.HTTP.Client
	client.CheckRedirect = func(next *http.Request, via []*http.Request) error {
		if len(via) >= 5 || !validReleaseAPIURL(next.URL.String()) {
			return errors.New("unsafe release API redirect")
		}
		return nil
	}
	response, err := client.Do(req) // #nosec G704 -- URL and every redirect target are validated public HTTPS and dialed via fetch.NewClient public IP pinning.
	if err != nil {
		return nil, 0, nil, &Error{Kind: "connection_failed", Cause: err}
	}
	defer func() { _ = response.Body.Close() }()
	if response.StatusCode != http.StatusOK && response.StatusCode != http.StatusNotModified {
		return nil, response.StatusCode, response.Header, nil
	}
	body, err := io.ReadAll(io.LimitReader(response.Body, maximum+1))
	if err != nil {
		return nil, response.StatusCode, response.Header, &Error{Kind: "response_read_failed", Cause: err}
	}
	if int64(len(body)) > maximum {
		return nil, response.StatusCode, response.Header, &Error{Kind: "response_too_large"}
	}
	return body, response.StatusCode, response.Header, nil
}

func parseReleaseAPIBody(body []byte, cfg ReleaseAPIConfig) ([]Release, error) {
	var root any
	decoder := json.NewDecoder(bytes.NewReader(body))
	decoder.UseNumber()
	if err := decoder.Decode(&root); err != nil || root == nil {
		return nil, &Error{Kind: "invalid_json", Cause: err}
	}
	var trailing any
	if err := decoder.Decode(&trailing); !errors.Is(err, io.EOF) {
		return nil, &Error{Kind: "invalid_json"}
	}
	var items []any
	if cfg.ItemsPath != "" {
		selected, ok := jsonNode(root, cfg.ItemsPath).([]any)
		if !ok {
			return nil, &Error{Kind: "invalid_json"}
		}
		items = selected
	} else {
		switch v := root.(type) {
		case []any:
			items = v
		case map[string]any:
			items = []any{v}
		default:
			return nil, &Error{Kind: "invalid_json"}
		}
	}
	if len(items) > releaseAPIMaxItems {
		items = items[:releaseAPIMaxItems]
	}
	releases := []Release{}
	seenVersions := map[string]bool{}
	locale := cfg.effectiveLocale()
	for _, item := range items {
		if _, ok := item.(map[string]any); !ok {
			continue
		}
		if !matchReleaseAPIItem(item, cfg.Match) {
			continue
		}
		if cfg.DraftPath != "" {
			if draft, ok := jsonBool(item, cfg.DraftPath); ok && draft {
				continue
			}
		}
		if cfg.PublishedPath != "" {
			if published, ok := jsonBool(item, cfg.PublishedPath); !ok || !published {
				continue
			}
		}
		rawVersion := strings.TrimSpace(jsonScalarString(item, cfg.VersionPath))
		if rawVersion == "" || utf8.RuneCountInString(rawVersion) > releaseAPIRawVerMaxRunes {
			continue
		}
		version := ReleaseVersion(rawVersion, "")
		if version == "" {
			continue
		}
		prerelease := false
		if cfg.PrereleasePath != "" {
			if flag, ok := jsonBool(item, cfg.PrereleasePath); ok && flag {
				prerelease = true
			}
		}
		if prerelease && !IsPrereleaseVersion(version) {
			version += "-prerelease"
		}
		if utf8.RuneCountInString(version) > releaseAPIVersionMaxRunes {
			continue
		}
		key := VersionKey(version)
		if key == "" || seenVersions[key] {
			continue
		}
		seenVersions[key] = true
		release := Release{
			Tag:          version,
			Version:      version,
			SourceLocale: locale,
			Prerelease:   prerelease,
			SourceURL:    releaseAPISourceURL(item, cfg),
		}
		if cfg.TitlePath != "" {
			if title := strings.TrimSpace(jsonScalarString(item, cfg.TitlePath)); title != "" {
				release.Title = truncateRunes(title, releaseTitleMaxRune)
			}
		}
		if cfg.PublishedAtPath != "" {
			if published := parseReleaseAPITime(jsonScalarString(item, cfg.PublishedAtPath)); published != nil {
				release.PublishedAt = published
			}
		}
		if notes := jsonScalarString(item, cfg.NotesPath); strings.TrimSpace(notes) != "" {
			release.Body, release.BodyHash = NormalizeMarkdown(notes)
		}
		releases = append(releases, release)
	}
	return releases, nil
}

func matchReleaseAPIItem(item any, match map[string]string) bool {
	for path, expected := range match {
		actual := jsonNode(item, path)
		switch v := actual.(type) {
		case string:
			if v != expected {
				return false
			}
		case json.Number:
			if string(v) != expected {
				return false
			}
		case bool:
			if strconv.FormatBool(v) != expected {
				return false
			}
		default:
			return false
		}
	}
	return true
}

func releaseAPISourceURL(item any, cfg ReleaseAPIConfig) string {
	if cfg.SourceURLPath != "" {
		if candidate := strings.TrimSpace(jsonScalarString(item, cfg.SourceURLPath)); domain.LinkHTTPS(candidate) {
			return candidate
		}
	}
	if domain.LinkHTTPS(cfg.SourceURL) {
		return cfg.SourceURL
	}
	return ""
}

func jsonNode(root any, selector string) any {
	value := root
	for _, part := range strings.Split(selector, ".") {
		switch v := value.(type) {
		case map[string]any:
			value = v[part]
		case []any:
			i, err := strconv.Atoi(part)
			if err != nil || i < 0 || i >= len(v) {
				return nil
			}
			value = v[i]
		default:
			return nil
		}
	}
	return value
}

func jsonScalarString(root any, selector string) string {
	switch v := jsonNode(root, selector).(type) {
	case string:
		return v
	case json.Number:
		return string(v)
	default:
		return ""
	}
}

func jsonBool(root any, selector string) (bool, bool) {
	v, ok := jsonNode(root, selector).(bool)
	return v, ok
}

func parseReleaseAPITime(raw string) *time.Time {
	raw = strings.TrimSpace(raw)
	if raw == "" {
		return nil
	}
	for _, layout := range []string{
		time.RFC3339Nano,
		time.RFC3339,
		time.RFC1123Z,
		time.RFC1123,
		"2006-01-02",
	} {
		if parsed, err := time.Parse(layout, raw); err == nil && parsed.UTC().Year() > 1 {
			utc := parsed.UTC()
			return &utc
		}
	}
	return nil
}
