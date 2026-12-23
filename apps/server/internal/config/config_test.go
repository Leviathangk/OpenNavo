package config

import (
	"bytes"
	"log/slog"
	"math"
	"net/url"
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"testing"
	"time"
)

func TestProbeRetryCapClampsAndWarns(t *testing.T) {
	var logs bytes.Buffer
	previous := slog.Default()
	slog.SetDefault(slog.New(slog.NewTextHandler(&logs, nil)))
	t.Cleanup(func() { slog.SetDefault(previous) })
	for _, configured := range []time.Duration{0, time.Second, 24 * time.Hour, 25 * time.Hour, time.Duration(math.MaxInt64)} {
		logs.Reset()
		cfg := validConfig()
		cfg.IndexNowProbeMaxRetryAfter = configured
		if err := cfg.Validate(); err != nil {
			t.Fatal(err)
		}
		want := min(configured, 24*time.Hour)
		if cfg.IndexNowProbeMaxRetryAfter != want {
			t.Fatalf("configured %s: got %s, want %s", configured, cfg.IndexNowProbeMaxRetryAfter, want)
		}
		if warned := strings.Contains(logs.String(), "level=WARN") && strings.Contains(logs.String(), "clamping to 24h"); warned != (configured > 24*time.Hour) {
			t.Fatalf("configured %s: unexpected warning: %s", configured, logs.String())
		}
		if want == 0 {
			want = 15 * time.Minute
		}
		if cap := ProbeRetryAfterCap(configured); cap != want {
			t.Fatalf("effective cap %s, want %s", cap, want)
		}
	}
}

func validConfig() Config {
	return Config{AppEnv: "dev", PublicBaseURL: "http://localhost:8080", WebBaseURL: "http://localhost:3000", AdminOrigin: "http://localhost:9527", DatabaseURL: "postgres://localhost:55432/opennavo", RedisURL: "redis://localhost:56379", CDNBaseURL: "http://localhost:9000/opennavo", HomebrewAPIBase: "https://formulae.brew.sh/api", JWTSecret: strings.Repeat("x", 32), DBMaxOpenConns: 30, JWTAccessTTL: 2 * time.Hour, JWTRefreshTTL: 168 * time.Hour, TZSchedule: "Asia/Shanghai", LogLevel: "info", TraditionalObjectsPerSecond: 20, TraditionalWritesPerMinute: 30}
}
func TestConfigurationValidation(t *testing.T) {
	cases := []struct {
		name   string
		change func(*Config)
	}{
		{"CATALOG_KINDS", func(c *Config) { c.CatalogKinds = "cask,formula" }},
		{"APP_ENV", func(c *Config) { c.AppEnv = "other" }}, {"DATABASE_URL", func(c *Config) { c.DatabaseURL = "mysql://localhost/db" }},
		{"JWT_SECRET", func(c *Config) { c.JWTSecret = "private-value" }},
		{"GITHUB_SETTINGS_ENCRYPTION_KEY", func(c *Config) { c.GitHubSettingsEncryptionKey = "short" }},
		{"SEO_SETTINGS_ENCRYPTION_KEY", func(c *Config) { c.SEOSettingsEncryptionKey = "short" }},
		{"WEB_INTERNAL_SECRET", func(c *Config) { c.WebInternalSecret = "short" }},
		{"negative probe interval", func(c *Config) { c.IndexNowProbeInterval = -time.Second }},
		{"excessive probe interval", func(c *Config) { c.IndexNowProbeInterval = 6 * time.Second }},
		{"negative probe retry cap", func(c *Config) { c.IndexNowProbeMaxRetryAfter = -time.Second }},
		{"prod", func(c *Config) { c.AppEnv = "prod" }},
		{"duration", func(c *Config) { c.JWTAccessTTL = 0 }}, {"url", func(c *Config) { c.CDNBaseURL = "file:///tmp" }},
		{"timezone", func(c *Config) { c.TZSchedule = "bad-zone" }}, {"log", func(c *Config) { c.LogLevel = "verbose" }},
		{"traditional objects", func(c *Config) { c.TraditionalObjectsPerSecond = 0 }},
		{"traditional writes", func(c *Config) { c.TraditionalWritesPerMinute = math.NaN() }},
		{"trusted proxies wildcard v4", func(c *Config) { c.TrustedProxies = []string{"0.0.0.0/0"} }},
		{"trusted proxies wildcard v6", func(c *Config) { c.TrustedProxies = []string{"::/0"} }},
		{"trusted proxies too broad v4", func(c *Config) { c.TrustedProxies = []string{"10.0.0.0/8"} }},
		{"trusted proxies too broad v6", func(c *Config) { c.TrustedProxies = []string{"fd00::/16"} }},
		{"trusted proxies unspecified", func(c *Config) { c.TrustedProxies = []string{"0.0.0.0"} }},
		{"usage country proxies wildcard", func(c *Config) { c.UsageCountryTrustedProxies = []string{"0.0.0.0/0"} }},
		{"ci oidc half configured", func(c *Config) { c.CIOIDCRepository = "opennavo/OpenNavo" }},
		{"ci oidc http issuer", func(c *Config) {
			c.CIOIDCRepository = "opennavo/OpenNavo"
			c.CIOIDCAudience = "https://admin.opennavo.com"
			c.CIOIDCIssuer = "http://token.actions.githubusercontent.com"
		}},
		{"short prod ci token", func(c *Config) {
			c.AppEnv = "prod"
			c.CIReleaseToken = "too-short"
		}},
		{"invalid desktop verify mode", func(c *Config) { c.DesktopVerifyArtifacts = "maybe" }},
		{"invalid desktop release repository", func(c *Config) { c.DesktopReleaseRepository = "not-a-repo" }},
	}
	cfg := validConfig()
	if err := cfg.Validate(); err != nil {
		t.Fatal(err)
	}
	for _, test := range cases {
		t.Run(test.name, func(t *testing.T) {
			c := validConfig()
			test.change(&c)
			err := c.Validate()
			if err == nil {
				t.Fatal("invalid configuration accepted")
			}
			if strings.Contains(err.Error(), "private-value") {
				t.Fatal("error exposes a value")
			}
		})
	}
}
func TestProductionAllowsGitHubPATToBeConfiguredAfterStartup(t *testing.T) {
	cfg := validConfig()
	cfg.AppEnv = "prod"
	cfg.CIReleaseToken = strings.Repeat("c", 32)
	if err := cfg.Validate(); err != nil {
		t.Fatal(err)
	}
	oidcOnly := validConfig()
	oidcOnly.AppEnv = "prod"
	oidcOnly.CIOIDCIssuer = "https://token.actions.githubusercontent.com"
	oidcOnly.CIOIDCAudience = "https://admin.opennavo.example"
	oidcOnly.CIOIDCRepository = "opennavo/OpenNavo"
	if err := oidcOnly.Validate(); err != nil {
		t.Fatalf("OIDC-only prod config rejected: %v", err)
	}
	if !oidcOnly.ShouldVerifyDesktopArtifacts() {
		t.Fatal("prod must verify desktop artifacts by default")
	}
	devCfg := validConfig()
	if devCfg.ShouldVerifyDesktopArtifacts() {
		t.Fatal("dev should not verify remote desktop artifacts by default")
	}
	devCfg.DesktopVerifyArtifacts = "true"
	if !devCfg.ShouldVerifyDesktopArtifacts() {
		t.Fatal("explicit DESKTOP_VERIFY_ARTIFACTS=true must enable verification")
	}
	oidcOnly.DesktopVerifyArtifacts = "false"
	if oidcOnly.ShouldVerifyDesktopArtifacts() {
		t.Fatal("explicit DESKTOP_VERIFY_ARTIFACTS=false must disable verification")
	}
}
func TestNonDevelopmentRejectsPublicExampleSecrets(t *testing.T) {
	raw, err := os.ReadFile("../../.env.example")
	if err != nil {
		t.Fatal(err)
	}
	example := map[string]string{}
	for _, line := range strings.Split(string(raw), "\n") {
		if name, value, ok := strings.Cut(line, "="); ok && !strings.HasPrefix(line, "#") {
			example[name] = value
		}
	}
	database, err := url.Parse(example["DATABASE_URL"])
	if err != nil || database.User == nil {
		t.Fatal("example DATABASE_URL has no credentials")
	}
	databasePassword, _ := database.User.Password()
	changes := map[string]func(*Config){
		"JWT_SECRET":               func(c *Config) { c.JWTSecret = example["JWT_SECRET"] },
		"S3_ACCESS_KEY":            func(c *Config) { c.S3AccessKey = example["S3_ACCESS_KEY"] },
		"S3_SECRET_KEY":            func(c *Config) { c.S3SecretKey = example["S3_SECRET_KEY"] },
		"ADMIN_BOOTSTRAP_PASSWORD": func(c *Config) { c.AdminBootstrapPassword = example["ADMIN_BOOTSTRAP_PASSWORD"] },
		"DATABASE_URL":             func(c *Config) { c.DatabaseURL = example["DATABASE_URL"] },
	}
	for name, change := range changes {
		value := example[name]
		if name == "DATABASE_URL" {
			value = databasePassword
		}
		if len(value) < 8 {
			t.Fatalf("example %s no longer carries a development value", name)
		}
		for _, appEnv := range []string{"staging", "prod"} {
			c := validConfig()
			c.AppEnv, c.CIReleaseToken = appEnv, strings.Repeat("c", 32)
			change(&c)
			err := c.Validate()
			if err == nil {
				t.Fatalf("%s accepted the public example %s", appEnv, name)
			}
			if strings.Contains(err.Error(), value) {
				t.Fatal("error exposes a value")
			}
		}
		c := validConfig()
		change(&c)
		if err := c.Validate(); err != nil {
			t.Fatalf("dev rejected the example %s: %v", name, err)
		}
	}
}
func TestLocalEnvironmentFileDoesNotOverrideEnvironment(t *testing.T) {
	t.Setenv("ONV_TEST_EXISTING", "environment")
	path := filepath.Join(t.TempDir(), "local.env")
	if err := os.WriteFile(path, []byte("# fixture\nONV_TEST_EXISTING=file\nONV_TEST_NEW='quoted value'\n"), 0600); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = os.Unsetenv("ONV_TEST_NEW") })
	if err := LoadEnvFile(path); err != nil {
		t.Fatal(err)
	}
	if os.Getenv("ONV_TEST_EXISTING") != "environment" || os.Getenv("ONV_TEST_NEW") != "quoted value" {
		t.Fatal("environment precedence or quoted value incorrect")
	}
}
func TestEveryDocumentedEnvironmentVariableHasAField(t *testing.T) {
	example, err := os.ReadFile("../../.env.example")
	if err != nil {
		t.Fatal(err)
	}
	names := map[string]bool{}
	typ := reflect.TypeFor[Config]()
	for i := 0; i < typ.NumField(); i++ {
		names[strings.Split(typ.Field(i).Tag.Get("env"), ",")[0]] = true
	}
	for _, line := range strings.Split(string(example), "\n") {
		if line == "" || strings.HasPrefix(line, "#") {
			continue
		}
		name, _, _ := strings.Cut(line, "=")
		if !names[name] {
			t.Errorf("missing config field %s", name)
		}
		delete(names, name)
	}
	if len(names) != 0 {
		t.Fatalf("example omits variables: %v", names)
	}
}

func TestS3PublicAndPrivateBucketConfiguration(t *testing.T) {
	cfg := validConfig()
	cfg.S3Bucket = "opennavo"
	if err := cfg.Validate(); err != nil {
		t.Fatal(err)
	}
	if cfg.S3PrivateBucket != "opennavo" {
		t.Fatalf("private bucket default = %q", cfg.S3PrivateBucket)
	}
	if cfg.S3PublicAccess != S3PublicAccessBucketPolicy {
		t.Fatalf("public access default = %q", cfg.S3PublicAccess)
	}

	customDomain := func(public, private string) Config {
		c := validConfig()
		c.S3Bucket, c.S3PrivateBucket, c.S3PublicAccess = public, private, S3PublicAccessCustomDomain
		return c
	}
	validCustomDomain := customDomain("opennavo-public", "opennavo-private")
	if err := validCustomDomain.Validate(); err != nil {
		t.Fatal(err)
	}
	for name, cfg := range map[string]Config{
		"missing private bucket": customDomain("opennavo-public", ""),
		"same bucket":            customDomain("opennavo", "opennavo"),
	} {
		if err := cfg.Validate(); err == nil {
			t.Fatalf("%s accepted", name)
		}
	}
	invalid := validConfig()
	invalid.S3Bucket, invalid.S3PublicAccess = "opennavo", "public-bucket"
	if err := invalid.Validate(); err == nil {
		t.Fatal("invalid S3_PUBLIC_ACCESS accepted")
	}
}
