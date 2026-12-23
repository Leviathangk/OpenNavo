package changelog

import (
	"net/url"
)

// SourceURL is the upstream endpoint a source reads, safe for job stats and logs: scheme, host and path
// only. Queries (paths, since, pages) and any credentials are never included. Unknown types give "".
func SourceURL(sourceType string, config map[string]any) string {
	switch sourceType {
	case "homebrew_commits":
		repo, _ := config["repo"].(string)
		if repo = NormalizeGitHubRepo(repo); repo == "" {
			return ""
		}
		return RedactURL("https://api.github.com/repos/" + repo + "/commits")
	case "github_releases":
		repo, _ := config["repo"].(string)
		if repo = NormalizeGitHubRepo(repo); repo == "" {
			return ""
		}
		return RedactURL("https://api.github.com/repos/" + repo + "/releases")
	case "release_api":
		raw, _ := config["url"].(string)
		if !validReleaseAPIURL(raw) {
			return ""
		}
		return RedactURL(raw)
	default:
		return ""
	}
}

// RedactURL drops userinfo, query and fragment from a URL.
func RedactURL(raw string) string {
	u, err := url.Parse(raw)
	if err != nil || u.Host == "" {
		return ""
	}
	return (&url.URL{Scheme: u.Scheme, Host: u.Host, Path: u.Path}).String()
}
