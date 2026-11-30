# Self-hosting OpenNavo

Run these commands from the repository root on your deployment host. This guide uses Docker Engine with Compose v2 (including profiles and `depends_on.required`), Node.js 24, pnpm 10, and Python 3.13. The desktop client requires a separate macOS build. Point your web, API, admin, and CDN DNS records at their intended endpoints, and allow inbound HTTPS/HTTP to Caddy. Keep PostgreSQL, Redis, and monitoring ports private.

## Configuration outside the checkout

```sh
install -d -m 700 "$HOME/.config/opennavo"
install -m 600 ops/.env.example "$HOME/.config/opennavo/production.env"
export COMPOSE_ENV_FILES="$HOME/.config/opennavo/production.env"
# Edit this file with your preferred editor before proceeding.
${EDITOR:-vi} "$COMPOSE_ENV_FILES"
```

`COMPOSE_ENV_FILES` tells every Compose invocation, including `migrate.sh`, `backup.sh`, and `rollout.py`, to load the external file. Export it again in every new shell or service environment. Existing exported variables override file values. Do not `source` an untrusted environment file, print expanded Compose configuration into public logs, or commit configuration copies.

Builds now provide hardened `postgres`, `asynqmon`, `redis`, and `caddy` targets alongside the application images. The PostgreSQL image retains the upstream Debian base and PostgreSQL 18 data layout; it rebuilds gosu and installs available OS fixes. Back up existing databases and check collation-version warnings before upgrading. The backup image contains PostgreSQL 18 client tools only.

Set all domains and public URLs to your own HTTPS origins. `WEB_BASE_URL`, `NUXT_PUBLIC_SITE_URL`, and `NUXT_PUBLIC_I18N_BASE_URL` must agree. Set `ADMIN_DIST` to an absolute path containing the built admin bundle. Caddy manages HTTPS for the configured domains. Reserve the configured Caddy address outside its dynamic IP pool and avoid subnet overlap with your host/VPN.

Generate independent secrets for JWT, API/MCP gateway authentication, release registration, OG signing, encryption, database users, and bootstrap/Grafana passwords. For each secret, generate a value with `openssl rand -hex 32` and paste it into the external file. Never reuse the public development or verification credentials. Keep the OG secret stable across replicas/restarts. Keep `GITHUB_SETTINGS_ENCRYPTION_KEY` stable if you use encrypted GitHub settings, and `SEO_SETTINGS_ENCRYPTION_KEY` stable if you store an IndexNow key or Cloudflare purge token in SEO settings. Set `WEB_INTERNAL_SECRET` so the worker can refresh cached pages after catalog changes; without it pages expire by their cache TTL. Translation AI is off until an administrator configures it in the admin panel, not through this file.

For the bundled PostgreSQL profile, use these connection shapes, substituting the independently generated hex passwords:

```dotenv
DATABASE_URL=postgres://opennavo_app:APP_PASSWORD@postgres:5432/opennavo?sslmode=disable
MIGRATION_DATABASE_URL=postgres://opennavo_migrate:MIGRATION_PASSWORD@postgres:5432/opennavo?sslmode=disable
APP_DATABASE_PASSWORD=APP_PASSWORD
MIGRATION_DATABASE_PASSWORD=MIGRATION_PASSWORD
```

For managed PostgreSQL, use the provider's host and required TLS parameters instead. Create the database and a migration role with schema/role-management privileges first; keep the application role separate. URL-encode passwords if they contain URI-reserved characters. The application role is provisioned by `db-permissions` after migrations.

## Request logs and IP addresses

The API's ordinary request logger records request IDs, route templates, status and duration without an IP address field. IP-based rate limits and administrator audit records still use source addresses. The bundled Caddy configuration does not enable access logging. If another reverse proxy sits in front of Caddy, disable its ordinary access log (for example, `access_log off;` in the relevant Nginx server block) or use a format that excludes client addresses and forwarded headers; check included configurations for overrides. Validate the configuration before a graceful reload.

This does not erase historical logs or disable proxy error diagnostics, which may contain client addresses. Review log rotation and infrastructure-provider retention separately, and describe actual behavior in the About configuration rather than promising a zero-log service.

## Build tagged images and admin assets

Use one reviewed source checkout. These local tags are examples; set the four image variables in the external environment file to exactly these tags, or replace them with your own immutable release tags/digests:

```dotenv
SERVER_IMAGE=opennavo-server:local
OPS_IMAGE=opennavo-ops:local
WEB_IMAGE=opennavo-web:local
MCP_IMAGE=opennavo-mcp:local
POSTGRES_IMAGE=opennavo-postgres:local
ASYNQMON_IMAGE=opennavo-asynqmon:local
REDIS_IMAGE=opennavo-redis:local
CADDY_IMAGE=opennavo-caddy:local
```

```sh
pnpm install --frozen-lockfile
pnpm --filter @opennavo/admin build
mkdir -p apps/admin/dist/third-party
cp -R docs/legal/third-party/. apps/admin/dist/third-party/
install -d /srv/opennavo/admin
cp -R apps/admin/dist/. /srv/opennavo/admin/
docker build --pull --no-cache --target server -t opennavo-server:local apps/server
docker build --pull --no-cache --target ops -t opennavo-ops:local apps/server
docker build --pull --no-cache --target postgres -t opennavo-postgres:local apps/server
docker build --pull --no-cache --target asynqmon -t opennavo-asynqmon:local apps/server
docker build --pull --no-cache --target redis -t opennavo-redis:local apps/server
docker build --pull --no-cache --target caddy -t opennavo-caddy:local apps/server
docker build --pull --no-cache -f apps/web/Dockerfile -t opennavo-web:local .
docker build --pull --no-cache -f apps/mcp/Dockerfile -t opennavo-mcp:local apps/mcp
```

Set `ADMIN_DIST=/srv/opennavo/admin`. Use a directory writable by your deployment user or arrange installation privileges separately. Published images can replace local builds: server, ops, postgres, asynqmon, redis, and caddy use `server-v*` tags, web uses `web-v*`, and MCP uses `mcp-v*`. Do not assume identically numbered tags exist across all products. Retain the license/notice bundle described in [third-party licensing](../docs/legal/THIRD_PARTY.md) with redistributed artifacts.

## Prepare S3-compatible storage

Production Compose does not start MinIO. Provision S3-compatible storage separately before initialization. Set `S3_ENDPOINT` to `host:port` without a URL scheme, `S3_USE_SSL=true` for TLS, the correct region/bucket, and a dedicated access key/secret. `CDN_BASE_URL` must be the public HTTPS base for this bucket's public objects, including a bucket path if your provider uses path-style URLs.

The initialization command below creates the bucket if absent and configures anonymous reads only for public prefixes. Its credential therefore needs bucket creation/policy permissions during initialization as well as object read/write/list permissions. If your provider prohibits bucket policy updates, have the storage administrator pre-provision the equivalent public-prefix policy and keep backup objects private. Inspect `apps/server/internal/storage` before adapting this policy; do not make the entire bucket public. Public app assets must be readable through `CDN_BASE_URL`, while database backups must remain inaccessible anonymously. Back up storage separately and configure retention/lifecycle policies deliberately.

### Cloudflare R2

R2 public access is bucket-wide through a Custom Domain or `r2.dev`, so it cannot reuse the MinIO
prefix policy. Create a public bucket (for example `opennavo-public`) and a separate private bucket
for database backups, then set:

```dotenv
S3_ENDPOINT=<ACCOUNT_ID>.r2.cloudflarestorage.com
S3_REGION=auto
S3_BUCKET=opennavo-public
S3_PRIVATE_BUCKET=opennavo-private
S3_PUBLIC_ACCESS=custom-domain
S3_MANAGE_BUCKETS=false
S3_USE_SSL=true
CDN_BASE_URL=https://cdn.<WEB_DOMAIN>
```

`storage-init` verifies both buckets and skips bucket-policy changes in `custom-domain` mode.
Clear `CDN_BASE_URL_INTERNAL`; it points at the MinIO container and has no R2 equivalent. Never
put `backups/` in the public bucket. See [cloudflare/README.md](cloudflare/README.md) for the
full R2, Pages, Tunnel and Access setup and cutover steps.

## Initialize in order

Choose one database mode and keep the same setting in later shells:

```sh
# Bundled PostgreSQL:
export COMPOSE_PROFILES=local-db
# For managed PostgreSQL instead, use: unset COMPOSE_PROFILES

docker compose -f ops/docker-compose.prod.yml config --quiet
docker compose -f ops/docker-compose.prod.yml up -d --wait redis
# Only for bundled PostgreSQL:
docker compose -f ops/docker-compose.prod.yml up -d --wait postgres

sh ops/migrate.sh
docker compose -f ops/docker-compose.prod.yml --profile ops run --rm storage-init
docker compose -f ops/docker-compose.prod.yml --profile ops run --rm seed

docker compose -f ops/docker-compose.prod.yml up -d --wait api worker web mcp public-mcp caddy
docker compose -f ops/docker-compose.prod.yml ps
```

`migrate.sh` runs migrations with the migration role, then grants the application role permissions. `seed` is idempotent; it does not sync the full external catalog. Log into the admin origin with your bootstrap credentials and change the password immediately. Confirm English `/` and Chinese `/zh` pages, login, API health, and MCP health. Inspect logs locally without copying credentials into reports. Trigger catalog operations deliberately through the supported admin/Agent workflows.

Profiles are additive: `local-db` starts PostgreSQL, `ops` exposes one-shot migration/seed/storage commands, `backup` enables the backup helper, and `monitoring` enables Prometheus/Grafana/asynqmon. Avoid a blanket `up` with `ops` enabled, which would start one-shot services indiscriminately.

## Page cache isolation upgrade

Web now uses a disposable `web-cache` Redis instance (768 MB, `allkeys-lru`, no persistence, 1 GB container limit). API rate limits, sessions and queues retain the existing `redis` instance. Public API query caches use `CACHE_REDIS_URL=redis://web-cache:6379/1`; invalidation messages still travel over business Redis and are applied to both stores. These must be separate Redis processes: selecting DB 1 instead of DB 0 does not isolate memory. Start `web-cache` before replacing web replicas. Custom/versioned deployment configurations must also set `NUXT_REDIS_URL=redis://web-cache:6379/0` and attach web/cache to the same network; rebuilding images alone does not change runtime environment variables.

After every old web replica has stopped using the business Redis, inspect DB 1 and remove only keys matching `opennavo:web:cache:*` there using incremental SCAN/UNLINK. Do not flush a database or change the business Redis to an eviction policy. Existing page caches otherwise remain until their old TTL expires (up to 24 hours), and an already-full instance can continue rejecting API requests during that period. Do not automatically purge previous build namespaces at application startup: an older replica may still serve traffic during rollout or rollback.

Verify repeated collection list/detail requests, Redis memory headroom and OOM counters after migration. Collection HTML and payload routes now use `no-store`; other routes keep their configured SWR policy on the dedicated cache. Public rate-limit storage failures return 503 with `Retry-After: 5` and a request-correlated server log; requests are never allowed through without a quota check. A rollback to the previous web image should retain the dedicated cache URL.

New cache writes retain page entries for at most one hour, image entries for six hours, and skip serialized entries over 512 KiB (including replacing an old value that has grown oversized). These are storage limits; route revalidation intervals are unchanged. Error renders captured by Nuxt async data return 503 and no-store instead of being cached as successful pages. Asynq dequeue failures use capped exponential backoff with jitter (250–500 ms initially, up to 30 s) and cancel on worker shutdown; empty queues and NOSCRIPT fallback are not treated as infrastructure failures. Lease renewal and task acknowledgement commands are unaffected.

For retired-build cleanup, first identify all build IDs still serving traffic. Set `CACHE_CLEANUP_REDIS_URL` to the database to inspect (the old business DB 1 for migration, dedicated cache DB 0 thereafter). From `apps/web`, run `node scripts/cache-cleanup.mjs --build RETIRED_ID --keep-build ACTIVE_ID`. Repeat `--keep-build` for every active build. This defaults to a read-only count/size preview; add `--apply` only after the retired replicas have stopped. The tool removes only the exact build prefix with bounded SCAN/UNLINK batches and rejects active build IDs. It does not discover replicas automatically, and must not be used while that retired build is still writing. Never run FLUSHDB/FLUSHALL.

API metrics now expose `opennavo_redis_*` with `role=business|cache`: memory, memory limit, OOM errors, evictions, cache hits/misses and probe availability. Prometheus warns at 70% business memory and escalates at 85%, detects OOM increases and unavailable probes. Cache eviction alone is expected and does not fire the business-memory alert. The existing API error-rate and queue-backlog alerts remain enabled. Monitor cache hit rate and API/DB load when tuning the 768 MiB budget; the initial 256 MiB filled up and evicted pages faster than their revalidation interval.

## Load controls

The reference host has two vCPUs, so routine background work must not compete with request handling:

- Cache invalidation messages are coalesced by each API subscriber: the first message after a quiet period applies at once, later ones within 10 seconds are merged into one pass, and `c:*` supersedes narrower patterns. Bulk admin or agent writes therefore cost one SCAN pass per interval instead of one per write. Changelog fetches invalidate only the affected package's release timeline, and only when they record new versions; catalog syncs that change nothing leave caches warm.
- Health checks run every 30 seconds with `start_period: 60s` and `start_interval: 2s`, so deployments still detect healthy candidates within seconds. Each probe is a `docker exec`; the previous 2–5 second intervals cost a measurable share of a core. Existing infrastructure containers keep their old interval until they are recreated during planned maintenance.
- The worker is limited to one CPU. Go adapts `GOMAXPROCS` to the limit.
- The API has a 1 GB memory limit with `GOMEMLIMIT=900MiB`, and decodes at most two uploaded images at a time (a 32-megapixel image needs about 128 MB). Bursts of uploads previously exceeded the old 512 MB limit and crash-looped the API through repeated OOM kills.
- PostgreSQL runtime settings for a small host are persisted in the data volume with `ALTER SYSTEM` and applied by `SELECT pg_reload_conf()` without a restart: `jit = off`, `max_parallel_workers_per_gather = 0`, `work_mem = '16MB'`, `log_min_duration_statement = '500ms'`, `log_temp_files = '10MB'` and `log_parameter_max_length = 0` (slow-query logs show statements but never bound values). Inspect them with `SELECT name, setting FROM pg_settings WHERE source = 'configuration file' AND sourcefile LIKE '%postgresql.auto.conf'`, and revert one with `ALTER SYSTEM RESET <name>` followed by a reload. Apply them again after restoring into a new data volume.

Crawler controls in `robots.txt` (generated per request from the site settings' crawler rules by `apps/web/server/routes/robots.txt.ts` with `packages/shared/src/robots.ts`) leave search engines and AI search/user agents (for example Claude-SearchBot, Claude-User, OAI-SearchBot, ChatGPT-User, Amzn-SearchBot, Amzn-User) on the default rules; these are locked and cannot be listed in the settings. SEO-tool crawlers (MJ12bot, SerpstatBot) are disallowed entirely. The limited training crawlers (by default ClaudeBot, GPTBot, Amazonbot, Bytespider, CCBot, Meta-ExternalAgent, anthropic-ai and MistralAI-Training) get `Crawl-delay: 10` and may not fetch `_payload.json` responses, the details and dependencies tabs, share images (`/_og/`), feeds (`/*/feed.xml`), URLs with a query (`/*?`) or the prefixes of languages not open for indexing (outside `pages.openLocales`). Do not enable the `@nuxtjs/robots` module's `blockAiBots`: it also blocks the AI search agents. Dependency tabs without dependencies, conflicts or dependents render `noindex, follow`. The production Cloudflare zone additionally blocks the two SEO-tool crawlers with a WAF custom rule (`Block SEO tool crawlers (MJ12bot, SerpstatBot)`); robots.txt alone takes hours to propagate through crawler caches. This dashboard rule is not stored in the repository, so recreate it when moving the zone.

### Origin capacity (2026-10-26)

The origin is a small host, so crawlers are answered from the Cloudflare edge where possible and held to a budget
where not:

- Edge lifetimes (`Cloudflare-CDN-Cache-Control`, set by `apps/web/server/utils/edgeCache.ts`): version history,
  articles and authors keep `max-age=172800, stale-while-revalidate=604800, stale-if-error=604800` (two days; the
  URL change feed purges them when they change and after every web release). App overview, details and dependencies
  pages keep `max-age=21600, stale-while-revalidate=300, stale-if-error=300`, matching the origin
  `s-maxage=21600, stale-while-revalidate=300`, so a revalidation still in progress cannot keep serving a copy for
  a day. The home page, lists and the other cached pages keep `max-age=600, stale-while-revalidate=86400,
  stale-if-error=86400`. Agents read the long and short lifetimes from the site index settings
  (`edgeCache.longTtlSeconds`, `shortTtlSeconds`).
- AI training crawlers (GPTBot, ClaudeBot, Amazonbot, Bytespider, CCBot, Meta-ExternalAgent, MistralAI-Training) each
  have a token bucket at the web origin whatever the load: 6 requests a minute with a burst of 12, matching
  `Crawl-delay: 10`; beyond it the web answers `429` with a `Retry-After` of one to three minutes. Requests the edge
  answers cost nothing. Buckets live in each web process: production runs one web container, and during a rolling
  deploy, briefly two, a crawler may get up to twice its budget.
- Runtime configuration (web container): `NUXT_LOAD_SHED_CRAWLER_PER_MINUTE` and `NUXT_LOAD_SHED_CRAWLER_BURST` set the
  budget, `NUXT_LOAD_SHED_ENABLED=false` turns off load shedding and the budget together, and the other `NUXT_LOAD_SHED_*` values
  (`apps/web/nuxt.config.ts`, `loadShed`) set the in-flight and event-loop-lag limits of the load levels.
- Effect: on the web's internal port, `curl -s http://web:9091/metrics | grep 'opennavo_web_load_shed_total'` lists
  refusals by `agent`, `tier` and `level`; `level="budget"` counts the 429s of spent crawler budgets, the other levels
  the 503s of load shedding. A steady `budget` count for one agent with few 503s means the budget, not the load,
  holds that crawler back.

## Backups and restore drills

**This project does not run the backup service.** The host owner reports taking a
whole-server snapshot daily, with the PostgreSQL data directory inside it; that is stated
here on the owner's word and nothing in this repository verifies it. Nothing below runs in
production: the deploy passes `--profile ops --profile automation` and never
`--profile backup`, so the `backup` service in `ops/docker-compose.prod.yml` starts only if
someone starts it by hand. Treat that service and `ops/backup.sh` as optional tools for a
single-database restore, not as evidence that production is backed up — check the host
snapshot instead.

The rest of this section applies only if you deliberately enable that optional path.

### Backup fact sheet

**Nothing in this repository can tell you whether production is backed up.** The snapshot
above is taken by the host owner with tooling outside this repository: no code here creates
it, no alert fires when it stops, and no metric reports when it last succeeded. That is a
deliberate split of responsibilities, not an oversight — but it means the only way to know
the backup is real is to check the host and write down the answer.

Keep this table current. Every row is either a fact you verified with the command beside it,
or `unknown`. **An unverified row is the finding.** Do not fill a row from memory or from
another document, and do not delete the `unknown` marker before the command has been run.

| # | Question | How to verify (on the host) | Record |
|---|---|---|---|
| 1 | Is a whole-server snapshot scheduled at all? | Whichever applies: `systemctl list-timers --all`, `crontab -l` and `/etc/cron.*`, or the provider's snapshot policy in its console | Mechanism and schedule, or `unknown` |
| 2 | When did a snapshot last succeed? | The same source as row 1, plus the provider's snapshot list | Date and time of the newest **successful** snapshot, or `unknown` |
| 3 | Does the snapshot include the PostgreSQL data directory? | Produce one **absolute host path** for the running server (see below), then check that path is inside the snapshot's scope | The absolute path and whether the snapshot covers it, or `unknown` |
| 4 | Does the snapshot include what the database does not? | Check the same scope covers the `.env` and `current-release.env` files, the Caddy volumes, and the object storage the app writes to | Each item covered / not covered, or `unknown` |
| 5 | When was a restore last actually performed, not just planned? | The restore drill below, run against a non-production copy | Date, and whether the restored data matched |
| 6 | Who is responsible for rows 1–4? | An agreement, not a command. **`owner: user`** — the user names the owner. Record `unknown` until they do | Name or role, or `unknown` |
| 7 | When was this table last reviewed? | An agreement, not a command. Read the date recorded beside this row against the quarterly cadence below | Date last reviewed and who reviewed it, or `unknown` |

**Row 5 is the one that matters.** Rows 1–4 establish that a backup exists; only a restore
establishes that it works. A snapshot nobody has ever restored is a hypothesis.

**Row 6 is not ours to fill.** Who is accountable for the backup is a decision for the user
and the organisation. Filling it in-house would mean assigning ourselves a responsibility and
then grading our own work. Leave it `unknown` until the user names someone.

**Review this table every quarter, and treat a row older than one quarter as `unknown`
again, whatever it says.** Row 7 records when that last happened. A stale answer reads
exactly like a current one, which is how a checklist becomes a decoration.

Record each verification in the operations record with the date, the person, and the answers.
When a row changes from `unknown` to a concrete answer, that change is the whole point of
this table — it is the first moment anyone can say the backup is real.

#### Checking the host snapshot

These commands read only. Run them on the host, not through the deploy key: the forced
command runs the deployment receiver, which accepts a deploy payload and nothing else.

```sh
# Scheduled jobs: systemd timers, then cron. One of these will show the snapshot job if
# it is scheduled from inside the host. A provider-side policy will not appear in either.
# The cron directories are listed explicitly rather than as /etc/cron.*: when that glob
# matches nothing, zsh aborts the command line before grep runs.
#
# Every fallback below says only that this command found nothing. It is not an answer:
# read it as "row 1 still `unknown`", never as "there is no backup".
systemctl list-timers --all 2>/dev/null | grep -iE 'snapshot|backup' || echo "no match here; row 1 stays unknown"
crontab -l 2>/dev/null | grep -iE 'snapshot|backup' || echo "no match here; row 1 stays unknown"
if [ -d /etc/cron.d ]; then
    grep -rniE 'snapshot|backup' /etc/cron.d /etc/cron.daily /etc/cron.hourly \
        /etc/cron.weekly /etc/cron.monthly /etc/crontab 2>/dev/null \
        || echo "no match here; row 1 stays unknown"
else
    echo "no /etc/cron.d here; row 1 stays unknown"
fi

# Filesystem-level snapshots, if the host uses one of these. Each block asks three
# questions in order, because they have three different answers:
#   is the tool installed?   -> if not, this method was never tested, and row 1
#                               stays `unknown`; it does not become "not LVM"
#   did the tool succeed?    -> lvs exits 0 and writes to stderr when it cannot read
#                               LVM metadata, so an empty stdout alone does not mean
#                               "no volumes"; stderr is what separates the two
#   did it list anything?    -> only now does an empty list mean this is not how the
#                               host snapshots
# No outcome here is a statement about whether a backup exists.

if command -v lvs >/dev/null 2>&1; then
    if ! ERR=$(mktemp "${TMPDIR:-/tmp}/lvs.XXXXXX"); then
        echo "no writable temporary directory, so this check did not run:"
        echo "  -> row 1 stays unknown"
    else
        OUT=$(lvs --noheadings -o lv_name,lv_time 2>"$ERR")
        if [ -s "$ERR" ]; then
            echo "lvs could not read LVM metadata, so this check did not run:"
            sed 's/^/  /' "$ERR"
            echo "  -> row 1 stays unknown"
        elif [ -n "$OUT" ]; then
            printf '%s\n' "$OUT"
        else
            echo "lvs ran cleanly and listed no logical volumes: not LVM, or LVM with nothing on it"
        fi
        rm -f "$ERR"
    fi
else
    echo "lvs not installed (package lvm2); LVM not checked, row 1 stays unknown"
fi

if command -v zfs >/dev/null 2>&1; then
    if ! ERR=$(mktemp "${TMPDIR:-/tmp}/zfs.XXXXXX"); then
        echo "no writable temporary directory, so this check did not run:"
        echo "  -> row 1 stays unknown"
    else
        OUT=$(zfs list -H -t snapshot -o name,creation 2>"$ERR")
        if [ -s "$ERR" ]; then
            echo "zfs reported an error, so this check did not run:"
            sed 's/^/  /' "$ERR"
            echo "  -> row 1 stays unknown"
        elif [ -n "$OUT" ]; then
            printf '%s\n' "$OUT"
        else
            echo "zfs ran cleanly and listed no snapshots: not ZFS, or ZFS with none"
        fi
        rm -f "$ERR"
    fi
else
    echo "zfs not installed; ZFS not checked, row 1 stays unknown"
fi

if command -v btrfs >/dev/null 2>&1; then
    if ! ERR=$(mktemp "${TMPDIR:-/tmp}/btrfs.XXXXXX"); then
        echo "no writable temporary directory, so this check did not run:"
        echo "  -> row 1 stays unknown"
    else
        OUT=$(btrfs subvolume list -s / 2>"$ERR")
        if [ -s "$ERR" ]; then
            echo "btrfs reported an error, so this check did not run:"
            sed 's/^/  /' "$ERR"
            echo "  -> row 1 stays unknown"
        elif [ -n "$OUT" ]; then
            printf '%s\n' "$OUT"
        else
            echo "btrfs ran cleanly and listed no snapshots: not btrfs, or btrfs with none"
        fi
        rm -f "$ERR"
    fi
else
    echo "btrfs not installed (package btrfs-progs); btrfs not checked, row 1 stays unknown"
fi
```

**Each block writes its stderr to a file of its own, not to `/tmp/lvs.err`.** A fixed
path is shared by everyone running this guide on the host: two runs at once overwrite each
other's file, so one operator reads the other's error as their own result — or clears it,
and a run that did fail is reported as having run cleanly. Measured with two processes on
one fixed path: the slower one read the faster one's stderr and its own error vanished.
`/tmp` is also world-writable, so anyone can pre-create that path as a symlink. `mktemp`
gives each run a fresh name and a file only its owner can open. The `XXXXXX` must be the
last part of the template: the BSD `mktemp` that ships with macOS only substitutes a
trailing run of `X`, and given `lvs.XXXXXX.err` it creates a file with those literal
characters and hands that name back, so the second run on the same host fails outright.
If `mktemp` itself fails, the block says the check did not run and row 1 stays `unknown`;
it does not fall through to "ran cleanly", which is the answer that would be wrong.

**The `lvs` field is `lv_time`, not `snap_time`.** `snap_time` does not exist in lvm2 — it
prints the whole field list to stderr and exits 5, so the command could never have returned a
snapshot time no matter what the host ran. If you copy this block somewhere else, keep the
field name.

**`zfs` needs `-H`, and it is the only one of the three.** `lvs` is already asked for
`--noheadings` and `btrfs subvolume list` prints no header, but `zfs list` prints its header
row regardless of whether any dataset matched. Without `-H` the emptiness test below reads
that header as a row, so a host with no ZFS snapshots at all would be reported as having some.

OpenZFS documents the flag in `zfs-list(8)`:

```
-H    Used for scripting mode. Do not print headers and separate fields by a single tab
      instead of arbitrary white space.
```

Read that as: the header is on by default, and `-H` is the switch that turns it off. The
effect on this block, run against a stub that imitates the default header:

```
zfs list    -t snapshot -o name,creation   -> OUT = 'NAME                  CREATION'  -> "listed no snapshots" never fires
zfs list -H -t snapshot -o name,creation   -> OUT = ''                                  -> "listed no snapshots" fires
```

The stub covers the block's branches; the man page is what says the real binary behaves that
way. A container cannot load the ZFS kernel module, so the real `zfs list` could not be run
here — if you have a ZFS host, confirm it there before trusting row 1 on one.

Keep the `-H` if you copy this block.

**`btrfs` needs `-s`, and unlike the other two it is not about headers.** `btrfs subvolume
list` lists every subvolume, snapshots among them, with nothing but the name to tell them
apart. Matching the output against the word `snapshot` is not a filter, in either direction.
Measured on a real btrfs filesystem in a container:

```
subvolume named snapshot-archive, no snapshot taken
  btrfs subvolume list /     -> '... path snapshot-archive'   -> the name match reports one
  btrfs subvolume list -s /  -> ''                            -> correctly reports none

snapshot taken, named backup1
  btrfs subvolume list /     -> '... path backup1'            -> the name match sees nothing
  btrfs subvolume list -s /  -> '... path backup1'            -> correctly lists it
```

`-s` is the tool's own type filter: `btrfs subvolume list --help` prints it under
`Type filtering:` as `-s   list only snapshots`. It reads what the filesystem recorded when
the snapshot was made, not what somebody named it afterwards.

Do not add `-o` here. `btrfs subvolume list --help` prints it under `Path filtering:` as
`-o   print only subvolumes below specified path`, and "below" means *directly* below: it is
not a recursive filter. Measured on a real filesystem:

```
snapshots as direct children of the mount
  list -s /mnt/r        -> '... path snapB'
  list -s -o /mnt/r     -> '... path snapB'        -> listed, no harm here

snapshots two levels down, under one/two
  list -s /mnt/top      -> '... path one/snapA'
                           '... path one/two/s1'
  list -s -o /mnt/top   -> ''                      -> both dropped
  list -s -o /mnt/top/one -> '... path one/snapA'  -> only the direct child

the layout that matters: / is the @ subvolume, snapshots sit in @snapshots beside it
  list -s /mnt/root     -> '... path @snapshots/daily-1'
                           '... path @snapshots/daily-2'
  list -s -o /mnt/root  -> ''   exit 0             -> both silently dropped
```

So the counter-example is not the first layout — that is where `-o` still works. It is the
last one, where `/` is a subvolume and every snapshot sits at least one level below it. Every
empty result above exits 0 and prints nothing, which is exactly the shape this section calls
"answers nothing": the block would record "no snapshots" on a host that has two. That last
layout is also the common one on Ubuntu and openSUSE, where `/` is the `@` subvolume and
snapshots live under `@snapshots` beside it, so it is the case most likely to be met.

`-o` also takes the path itself; it does not add to the one already on the command line.
`btrfs subvolume list -s -o /mnt/top /mnt/top` prints `exactly 1 argument expected, 2 given`
and exits 1, so the "keep the path, add `-o`" reading is not a form that runs.

Keep the `-s` if you copy this block. A host where this prints nothing is covered by the
paragraph below: none of these commands can report a backup as absent.

**A command that fails answers nothing.** None of the commands above can report that a backup
is *absent*: they can only fail to find one. If one exits non-zero or prints nothing, the row
it feeds stays `unknown` — it does not become "no". That is why the fallback messages name the
row rather than the conclusion: a message saying "no backups scheduled" would be a finding
these commands cannot produce.

#### Where the database actually keeps its data

Row 3 asks whether the snapshot contains the database, so the answer has to be **one absolute
path on the host**. A service name, a container id, or a path inside a container does not
answer it. Work out that path with the commands below, then check that the path is inside the
snapshot's scope.

The compose file's `postgres` service is not how production necessarily runs the database. It
sits behind the optional `local-db` profile, and the deploy never enables that profile — it
passes `--profile ops --profile automation`. Production may run PostgreSQL on the host
instead, in which case there is no `postgres` container and no `postgres-data` volume. Read
the host; do not copy the compose file.

**Do not reconstruct the project name either.** The compose file's header says `name:
opennavo-prod`, but the deploy passes `-p <project>` from `/etc/opennavo/github-deploy.json`
(`ops/github-deploy.py`, `compose()`), and `-p` wins over the header. The two agree only if
that config happens to hold `opennavo-prod`. The commands below ask Docker for the project
label the container actually carries, so no name has to be assumed.

```sh
# Read-only. None of these can prove a backup is missing: when one fails or prints
# nothing, the row it feeds stays `unknown`. It never becomes a "no".

# 1. Is there a PostgreSQL container at all? Asking Docker by label needs no env file
#    and no project name, and unlike `docker compose ps -q` it also finds a stopped
#    container — which is exactly the one whose data you still have to back up.
docker ps -a --filter 'label=com.docker.compose.service=postgres' \
  --format '{{.ID}}  {{.Label "com.docker.compose.project"}}  {{.State}}'

# 2. If step 1 printed exactly one id, ask for its mounts. For a named volume the
#    source is already the absolute host path. If it printed several, every one is a
#    candidate data directory until you know which server is live.
CONTAINER=$(docker ps -a --filter 'label=com.docker.compose.service=postgres' \
  --format '{{.ID}}' | head -1)
if [ -n "$CONTAINER" ]; then
    docker inspect --format '{{range .Mounts}}{{.Type}} {{.Source}} -> {{.Destination}}{{"\n"}}{{end}}' "$CONTAINER"
else
    echo "no PostgreSQL container; go to step 3"
fi

# 3. A PostgreSQL installed on the host has no container. Its postmaster command line
#    carries -D when the server was started that way, and that is the data directory.
#    No match here means this way of asking did not find it, not that there is no server:
#    a server started with its compiled-in default has no -D. Step 4 asks it directly.
ps -eo pid,args 2>/dev/null | grep '[p]ostgres.*-D' \
  || echo "no postmaster started with -D; row 3 stays unknown until step 4 answers"

# 4. Otherwise ask the server. This needs a superuser or `pg_read_all_settings`: a
#    plain application role gets "permission denied to examine data_directory", which
#    is a privilege limit, not a missing directory.
psql "postgresql:///postgres" -Atc 'show data_directory'
```

**Then answer row 3 from the path, not from a command's exit code.** Finding the path does
not prove it is snapshotted, and failing to find it does not prove the database is
unsnapshotted. Compare the path against what the snapshot actually covers — row 1's
mechanism — and record the path, or `unknown`.

**A container's data directory is usually below the mount, not at it.** The compose file
mounts the volume at `/var/lib/postgresql`, and the server inside reports
`/var/lib/postgresql/18/docker` as its `data_directory`. The snapshot only has to cover the
mount point; the path to record is the host source from step 2, which is the parent of both.

**If the answer is a container file path, you have stopped one step early.** `/var/lib/...`
inside the container is not a host path unless it is bind-mounted, so translate it through
step 2's mount table before writing anything down.

#### Restore drill

The drill restores a snapshot into a throwaway environment, never over production. Two
properties make it safe to run:

- it targets a copy, so a wrong command costs a discarded directory rather than the live data;
- it measures whether the restored data matches, so a snapshot that restores to an empty
  database fails the drill instead of passing it.

A drill that only checks the restore command exited zero proves nothing: `pg_restore`
succeeds on an empty dump. Compare row counts for a few tables before and after, and keep the
comparison with the date in the operations record.

If the snapshot is a whole-server image, the drill is: start a throwaway server from the
snapshot, and query the database there. Do not test the snapshot by restoring it onto the
production host.

The optional single-database path below has its own drill, which requires a second database
and the object storage credentials. It is not the drill for the host snapshot.

### Optional single-database backup

The ops image includes PostgreSQL tools. The helper reads `MIGRATION_DATABASE_URL` through Compose and uploads backups to private object storage:

```sh
# One backup now; save the returned object key in your private operations record.
sh ops/backup.sh
# Start scheduled backups (also creates one at startup).
docker compose -f ops/docker-compose.prod.yml --profile backup up -d backup
# Optional monitoring; requires GRAFANA_ADMIN_PASSWORD.
docker compose -f ops/docker-compose.prod.yml --profile monitoring up -d prometheus grafana asynqmon
```

Monitoring binds to loopback; use an SSH tunnel or another authenticated private access path. Database backups do not replace backups of S3 objects, environment secrets, Caddy volumes, or release artifacts.

The API metrics endpoint exports `asynq_queue_size{queue,state}` for pending, active, scheduled,
retry, archived and aggregating tasks, plus `asynq_queue_latency_seconds` (oldest pending task).
Inspection uses a dedicated Redis pool with 250 ms I/O timeouts, a one-second collection deadline,
and a 15-second cache. `opennavo_queue_metrics_collection_success=0` reports inspection failure;
queue observations are omitted on failure rather than reported as zero. Prometheus does not need
worker scraping for these metrics. QueueBacklog counts pending and retry tasks only, deduplicated
across API replicas, and warns above 10,000 for five minutes. Scheduled and archived tasks remain
visible without inflating actionable backlog. QueueLatency warns if the oldest pending task waits
more than five minutes for five minutes, catching a stalled small queue before the volume limit.
QueueMetricsUnavailable warns after one minute without a successful inspection. The retired server
LLM integration no longer records monthly usage or budgets; the LLMTokenBudget alert and budget
panel have been removed. Historical translation counters do not represent a monthly budget.

Daily cleanup retains terminal `url_notify_outbox` receipts (`announced`, `dead`) for 14 days from
`updated_at`. Superseded dead receipts may be removed immediately: they neither retry nor count as
current failures once a newer receipt for that URL exists. Pending, invalidated and probed rows are
never aged out. Each transaction deletes at most 1,000 rows, skips locked rows and has a two-second
statement timeout; each daily run performs at most 100 batches (100,000 rows). Remaining eligible
rows wait for the next run. The cleanup result reports `urlNotifications`. The latest `/` settings
receipt is retained even past 14 days: a dead settings receipt blocks delivery until a later settings
refresh supersedes it, and a successful one proves that earlier failures no longer block delivery.
Newer receipts witnessing an older dead receipt survive until that dead receipt has been removed.
Probe and purge cooldowns live in `url_notify_state` and are unaffected. The displayed ordinary
dead-announcement count uses the same 14-day window; a current dead settings barrier stays visible.

Before rolling out this change, apply migration 00114 (nullable language scopes on catalog and
content URL changes) and 00115 (concurrent indexes for notification history/cleanup). Old binaries
ignore the new columns; old rows and old writers keep NULL, meaning all languages. New readers
union scopes per app, with any NULL overriding the union. Pure translations, Traditional Chinese
derivation/withdrawal/rollback and collection translation triggers scope refreshes to changed
languages. An oversized purge retry queue collapses only the sections/languages it contains. Source-language and English fallback changes, structural edits and full revision restores
remain all-language changes. API cache invalidation remains by application. IndexNow still uses
page eligibility for live apps; closed Traditional pages are refreshed and purged without announcement.
Explicitly rerunning the backfill command preserves its converter receipts and processes remaining objects; this
migration does not force another derivation. Already queued unscoped notifications remain unscoped.
Rollback application images before dropping the scope columns. Concurrent index builds can be
retried after interruption; migration 00115 drops and rebuilds its own indexes to recover invalid builds.


Test restore against a separate empty database first. Use a separate external environment file whose `MIGRATION_DATABASE_URL` points to that disposable target and whose S3 credentials can read the saved backup. The restore operation replaces database contents; never point a drill at the live database.

```sh
export COMPOSE_ENV_FILES="$HOME/.config/opennavo/restore-drill.env"
export BACKUP_OBJECT_KEY='replace-with-the-key-returned-by-backup-create'
docker compose -f ops/docker-compose.prod.yml --profile backup run --rm --no-deps backup restore "$BACKUP_OBJECT_KEY"
```

Validate row counts and application reads on the restored database. Return `COMPOSE_ENV_FILES` to the deployment file before later operations.

## Upgrade and rollback

Back up first and retain the old image digests, static admin bundle, external environment, and schema version. Review migration compatibility before changing tags. Pull or build new images, update the external file, then inspect the backend rollout plan:

```sh
export COMPOSE_ENV_FILES="$HOME/.config/opennavo/production.env"
sh ops/backup.sh
python3 ops/rollout.py
python3 ops/rollout.py --apply
docker compose -f ops/docker-compose.prod.yml up -d --wait --no-deps web mcp public-mcp caddy
```

The rollout requires two healthy API replicas, applies migrations/permissions, replaces APIs one at a time using a temporary third replica, then updates the worker. Install the matching admin bundle separately. A failed migration or incompatible schema may require a planned database restore, not merely an old image. Do not automatically run down migrations on production. For image-only rollback with a compatible schema, restore the previous tags and admin bundle, then repeat the rollout and frontend/MCP update. Keep the old backup until post-upgrade checks pass.

## Verification limits

`python3 ops/lint.py` and the deployment unit tests validate configuration without deploying. `ops/verify-production.py` creates a fixed isolated verification stack; it is not a command for an existing production deployment. Browser verification must use browser-use CLI. Run restore and full-stack checks on a disposable host before relying on this configuration in production.

The deployment configuration tests require the Docker CLI and its Compose v2 plugin because they run `docker compose config`; when Docker is unavailable, `ops/test_mcp_deployment.py` skips with that prerequisite in its reason. Install Docker Engine or Docker Desktop with Compose before expecting those tests to execute.

The H1 public-MCP reclaim integration test runs separately from the fast
`test_*.py` suite:

```sh
python3 -m unittest discover -s ops -p 'integration_test_*.py' -v
```

It requires a reachable Docker daemon and Compose, and skips cleanly when either
is unavailable. It uses `busybox:1.37.0` (pulled if necessary), a temporary bridge
with an unused subnet, and uniquely labelled containers with no published host
ports. It disconnects a stopped rollback target exactly as the receiver's reclaim
step does, starts a candidate, invokes the receiver's real rollback/Compose path,
and checks the restored fixed IP and HTTP reachability from another container.
Caddy reload, MCP JSON-RPC and monitoring are stubbed in this network fixture.
Test containers, the bridge and temporary files are removed even on failure.

## GitHub production and desktop releases

`Deploy production` is a manual workflow. Select a commit on `main`; backend,
frontend, and security CI must have passed for that exact commit. The workflow
builds Linux amd64 server/web/MCP images in GHCR, builds the admin bundle, and
sends immutable image digests and the checked admin archive to the production
SSH receiver. This workflow targets the existing versioned Compose/Caddy
installation; it does not initialize a new server or replace databases/storage.

Create a `production` GitHub Environment with `DEPLOY_HOST`, `DEPLOY_USER`,
`DEPLOY_SSH_KEY`, and `DEPLOY_KNOWN_HOSTS` secrets. Use a dedicated SSH key whose
host-side authorized_keys entry uses `restrict,command="/usr/bin/python3 /path/to/github-deploy.py"`. The key can invoke only the deployment
receiver, not an interactive shell or port forwarding. Pin the host key from a
trusted existing connection. Do not store the server password in GitHub.

Install `ops/github-deploy.py` as a root-owned file. Its private host configuration
is `/etc/opennavo/github-deploy.json`, with `root`, `project`, `registry`,
`compose_file`, `caddy_file`, `caddy_container`, `postgres_container`,
`postgres_user`, `postgres_database`, `local_origin`, and a `checks` list of
`{host,path}` entries. The existing installation must have `.env`,
`current-release.env`, and `deploy/rolling.compose.json`. Initialize private
`deploy/github-state.json` with `services` mapping api/web/mcp/admin to their
currently routed Compose service names. Never commit these host files: rendered
Compose data and release snapshots contain credentials.

### Letting deployments install the receiver

`ops/deploy-bootstrap.py` runs between the SSH key and the receiver. The forced
command points at it instead of at `ops/github-deploy.py`. It reads the payload,
fetches `ops/github-deploy.py` for the payload's exact revision from
`raw.githubusercontent.com`, hashes it three ways (the digest in the payload, the
bytes it downloaded, the file it wrote), compiles and self-checks it, and only then
points `receiver/current` at it. It hands the payload to the receiver through a
pipe and never through a file, because the payload carries the registry token.

Before switching, it asks the staged receiver `--probe`. That entry point imports
the receiver, reads the host configuration and takes its lock, then stops — it
sweeps nothing, reads no payload and changes nothing except that it may create the
lock file itself, as taking a lock does. `<root>/deploy` must already exist for
this: the bootstrap creates it (mode `0700`) before asking, and the receiver's
`main()` does the same on every deployment, so a deployment on a host that predates
this needs no manual step. Running `--probe` by hand is the exception: it repairs
nothing, by design, so create `<root>/deploy` (mode `0700`) first or it exits 1 with
`No such file or directory` on the lock path. It answers **0** when it can
start, **2** when another deployment holds the lock, and anything else for a real
failure. Busy gets its own code because `main()` exits 1 both for a lock it cannot
take and for every other failure; a success/failure pair would report a running
deployment as a broken receiver.

`--probe` is not the main guard against a receiver that cannot load. `py_compile`
and `--self-check` run first and catch that; the probe adds the host configuration
and the lock, which those two do not touch.

The bootstrap is the trust root: a deployment may never replace it, so operators
still install it by hand, and `ship.mjs` excludes it. It also takes no lock across
the handover — the receiver takes its own lock unchanged once it starts. Only the
two pointer renames run under the deployment lock.

A payload without a `receiver` field is not a receiver install. The desktop
publish carries none on purpose: that workflow checks out `desktop-v<version>` tag,
not a main commit, so it has no main revision to name. **It must never carry one.**
The bootstrap fetches the receiver for whatever revision the payload names, and a
tag's receiver is far behind `main` — 591 to 1884 lines, with the newest tag
`desktop-v0.1.24` still 591 behind — so naming the tag would downgrade the program
that runs every deployment on the host. The bootstrap runs whatever receiver is
already `current` and passes the payload through untouched. The same path serves a
sender older than this file.

**What stops that today is a coincidence, not a guard.** Those tags have no
`--self-check`, so a payload naming one would fail the bootstrap's verification
step and be refused. Nothing in this design measures the gap, and the coincidence
disappears the moment an old tag gains the flag. Check the tag against `main`
before publishing after a receiver change.

**A newly installed receiver that then fails is put back.** If the receiver exits
nonzero or overruns its 900-second deadline, `receiver/current` returns to
`receiver/previous` and the failure names the revision it went back to. For the
nonzero case the message leads with `the deployment failed on its own terms`, not
with a broken receiver: the receiver exited by design, and the cause is in the log
above. Read it that way when paged. The next deployment installs its own revision
regardless, so the cost is one extra install. This matters most for the desktop
publish above: it carries no receiver and would otherwise keep using a receiver
that cannot deploy. Failures *before* the switch — a digest mismatch, a failed
compile or self-check, a receiver that cannot start, another deployment holding
the lock — never move `current` at all.

The 900-second deadline is shorter than the SSH client's own timeout in
`send-deployment.py` (1500 seconds), and it has to be: the SSH timeout runs from
process start, so the fetch, the two check steps and the probe all count against
the same budget. Run out of it and the SSH client gives up first — the rollback
still happens, but the operator sees a bare SSH timeout instead of the message
naming the receiver that was restored. The budget is
`PRE_RUN_LIMIT + RUN_TIMEOUT + REPORT_MARGIN` (390 + 900 + 60 = 1350 against
1500, 150 seconds left), and a test recomputes it from both files. `REPORT_MARGIN`
is the room after the last timeout — killing the receiver, restoring the pointer
and printing what came back — which no timeout above covers. A budget that merely
equals the SSH timeout has no room for the sentence that explains what happened.

**Order matters, and it cannot be reversed.** A receiver without `--self-check`
fails the bootstrap's verification step on every deployment:

1. Merge the receiver change that adds `--self-check` to `ops/github-deploy.py`.
2. Merge `ops/deploy-bootstrap.py` and the payload fields that name it.
3. Only then change the host's forced command, in one window.

Migrating takes about ten minutes to prove the new command works and about thirty
minutes to include one real deployment. Roll back in two steps, not one: restore
the previous `authorized_keys` line **and** point `receiver/current` back at
`receiver/previous`; restoring the key alone leaves the new receiver installed.

**Before copying the bootstrap to the host, confirm the host resolves and reaches
`raw.githubusercontent.com`.** A host without that route fails closed — it refuses
to install rather than installing something unverified — but the failure appears
in the bootstrap, where it looks like a broken receiver. The bootstrap names the
fetch step explicitly for this reason. This fetch is a dependency the deployment
channel did not have before.

The receiver validates image digests and source revision labels, checks archive
paths/checksum, preserves old hashed assets, takes and validates a PostgreSQL
backup, applies migrations and grants, starts healthy candidates, and switches
Caddy routes. It then updates the worker and verifies routes again. A failed
switch restores old routes and the worker; it never runs down migrations.
The Caddy bind mount is the host file named by `caddy_file`, so the receiver
copies that live file into each release and rewrites only release aliases. Before
switching, it writes a durable `Caddyfile.bak` next to the live file and validates
a staged copy of `Caddyfile.next`. It then writes the live file in place and
validates/reloads Caddy. A validation, write or reload failure restores the live
file from `Caddyfile.bak`; the release's `before-caddy` snapshot is also retained.
For public MCP it maintains a marker-delimited route in the unique
`WEB_DOMAIN` site block, immediately before the catch-all web proxy; a missing
or ambiguous block aborts preparation before any switch. The post-switch check
then sends streamable HTTP JSON-RPC `initialize` and `tools/list` requests
through Caddy and requires at least one tool. The `Host` header comes from
`public_mcp_host` when set, otherwise from `web_domain` in the receiver
configuration or `WEB_DOMAIN` in the host `.env`; it is never taken from a
`checks` entry, so a homepage check cannot point the probe at the admin MCP.
A missing `WEB_DOMAIN` and `public_mcp_host` aborts the deployment with a
clear error. The `/mcp/x` sub-path probe also requires the public-MCP route's
body marker (`opennavo-public-mcp-subpath`), so a site-wide or upstream 404
cannot pass as a healthy public route; releases deployed before the marker
existed are still accepted while their own live Caddyfile lacks it. Public-MCP
failures back off exponentially (2/4/8/16 s) so a short post-switch cold start
does not exhaust the five attempts or the 60/min per-client quota. Every
public-MCP failure keeps its endpoint, status and a redacted body preview in the
deploy log; a missing `public_mcp_host`/`WEB_DOMAIN` is a permanent
configuration error, so its fixed message is printed once and the run stops
instead of retrying. At startup,
before reading a payload, the receiver removes
`.<name>-<random>` temp files older than an hour that an interrupted atomic
write left in the root, `deploy/`, release or Caddy directories.
Schema changes must remain compatible with the previous application during the
rollout. After both route checks and the worker update succeed, the receiver stops
all retired application containers, retains at most one stopped previous release
for operator-controlled rollback, and removes older application containers. It
also bounds the rolling Compose overlay and state history to the current and
immediately previous releases. Keep versioned application service names out of
`depends_on` in the host's base Compose file: retired releases are pruned from
the overlay, and the receiver's `compose config` check then aborts the deployment
before the backup, migrations or route switch. Infrastructure containers and data volumes are
not removed. The receiver then bounds disk use. It keeps the newest five `gh-*` release snapshots
(optional `release_retention` in the host configuration, minimum two); each snapshot holds that
deployment's pre-migration database dump. The live and previous snapshots are always kept, as is
any snapshot a container still mounts. Older `gh-*` snapshots are deleted. The receiver also
removes OpenNavo server, web and MCP images that neither a container (running or stopped) nor
the current release’s rollback Compose configuration references. Rollback references are resolved
to image IDs first; a failed lookup skips image cleanup. It
removes them by image ID with `docker image rm`, without force. Manual snapshots and other
files under `releases/` are left to the operator. These pre-migration dumps are not a
backup schedule: keep scheduled, off-host backups as well. Retention problems are
reported but never fail a verified deployment; the next deployment retries them. Start the previous application
services and verify their health before restoring their routes during a manual
rollback. Cleanup failures do not roll back a verified release; retrying the same
revision verifies the live routes and resumes cleanup. First inspect a failed run on the server; logs
intentionally omit expanded Docker/Compose errors that could reveal secrets.
The registry token is job-scoped and stored only in a temporary Docker config.
The receiver pulls the three images in parallel, writes the pre-migration dump with zstd
compression (falling back to pg_dump's default where the server lacks zstd), and prints each
phase's duration to the workflow log. Deployments never update the receiver itself: reinstall
the root-owned host copy after every change to `ops/github-deploy.py`.

### Production image and build-cache cleanup

Keep all images referenced by existing containers, including stopped containers,
and the exact image digests or local tags needed by the immediately previous
release. Include its API, web, MCP, admin, and worker image requirements. Resolve
references to image IDs before selecting deletions: multiple tags can refer to
the same image, and a local hotfix may differ from the release's source revision.
The current release's `before-rolling.json` and `before-release.env` snapshots
record the previous deployment's image references. Keep its static assets,
configuration snapshots, and database backup available separately.

Remove only older, unreferenced OpenNavo application images with
`docker image rm <explicit-tag-or-digest>`, without force. Preserve infrastructure
images. Do not use broad `docker image prune -a` when rollback images have no
retained containers: it can remove those images too. The deployment receiver applies
this rule automatically after each verified deployment (see above). Manual cleanup is
only needed for local hotfix tags, images from failed deployments before the next
successful one, or a stuck retention step.

Unused build cache can be reclaimed with `docker builder prune -af` when no build
is in progress. This may make future builds slower, but does not remove runtime
data volumes. Never add `--volumes` or run volume pruning as part of image cleanup.
Compare `docker system df` before and after, verify retained rollback images with
`docker image inspect`, check current container health, and verify the public
website and admin routes after cleanup. Image sizes share layers, so summing
individual image sizes does not measure reclaimed disk space.

For desktop builds, configure the Apple certificate/P12 password/signing identity,
App Store Connect issuer/key ID/P8, and matching Tauri updater private key as
repository Secrets required by `release-desktop.yml`. Set `DESKTOP_API_BASE` and
`WEB_BASE_URL` as Variables; they default to the public production URLs. The build
no longer touches the admin API, so it needs neither `ADMIN_API_BASE` nor
`CI_RELEASE_TOKEN`. A password-protected updater key additionally needs
`TAURI_SIGNING_PRIVATE_KEY_PASSWORD`. Never replace an installed client's updater
key without a deliberate key migration.

After CI passes, push a `desktop-vX.Y.Z` tag to create signed/notarized arm64 and
Intel updater archives plus a universal DMG. A prerelease suffix selects beta.
The build publishes GitHub assets only; it no longer registers a backend draft.
Then run `Publish desktop update` with that version. It is gated by the
`production` Environment and downloads the release assets to rebuild the
registration body and Homebrew cask from their bytes, asks the production host to
register the release idempotently (`register-desktop`), and activates the manifest
with the production-local `desktop-publish` command. This keeps database/S3
credentials and the CI token off GitHub. The host-side receiver must be updated
before the first run that uses these actions. Publishing the same tag again is not
a version upgrade: use a new version for changed artifacts. Run `Update desktop tap`
after the stable release is published; it reads the published release through the
same receiver (`desktop-release-info`) instead of calling the public API.

Those lookups run on the production host because the zone's Bot Fight Mode
challenges GitHub runner egress to `api.opennavo.com` regardless of user agent or
TLS fingerprint. On the Free plan the challenge cannot be excepted by WAF custom
rules, IP Access Rules, or Page Rules, so the workflows must not depend on that
edge path. The receiver reaches the API container directly, which avoids Caddy
and the challenge.

Existing separate `server-v*`, `web-v*`, and `mcp-v*` workflows remain available
for image distribution. Their tag publications and desktop tag publications now
require successful CI for the exact source commit. Manual build-only runs do not
publish packages. Repository changes are not deployed merely by pushing `main`.

### Isolating share-image load and keeping release metrics current

The web service uses `NUXT_REDIS_URL` for HTML and
`NUXT_IMAGE_REDIS_URL` for the `cache:nuxt-og-image` submount. Production
Compose provides a separate `image-cache` Redis process (384 MiB eviction
budget, 512 MiB container limit, no persistence or published port). Redis
database numbers alone do not isolate memory. Empty `NUXT_IMAGE_REDIS_URL`
retains the previous shared-cache behavior for existing local installations.
The rolling receiver also provisions this disposable service before starting
new web candidates and passes its URL into the candidate environment. Existing
image entries in the page pool expire naturally within six hours; no broad
cache flush is needed. Plan for up to 512 MiB additional container memory.

`NUXT_LOAD_SHED_IMAGE_IN_FLIGHT` defaults to 2 per web process. It bounds
admitted image requests, including cache reads; excess requests receive an
uncached 503 with Retry-After and the `image_capacity` metric label. The bound
is not a CPU quota or a separate renderer process. Already-admitted image
requests pass a server-only capability to their internal island rendering
calls, which do not reserve a second request slot or release their parent's
slot. Direct external island requests remain subject to admission controls.
Image request concurrency is exported as `opennavo_web_image_in_flight`.

Install the updated `ops/github-deploy.py` receiver on the deployment host as
part of rollout; updating application images alone does not update the host
receiver. It discovers the running Prometheus container by Compose labels,
updates simple static API/web scrape jobs to the selected release, preserves
other jobs and global/rule configuration, validates with promtool, hot reloads,
and waits for both targets to be UP. Failure restores the prior config, and
route rollback also points monitoring back to the previous services. Same-SHA
retries repair monitoring before retiring old containers. Unfamiliar API/web
scrape job layouts are rejected for operator review instead of silently losing
custom authentication, relabeling, or discovery settings. Prometheus must share
the default network with the application services; its config must be a host
bind mount at `/etc/prometheus/prometheus.yml`. Each release stores a private
`before-prometheus.yml` snapshot; the bind-mounted file is updated in place.
A host without a running Prometheus service is explicitly reported and skipped.

### Usage countries on existing hosts

The API counts a usage report under its `CF-IPCountry` country only when the
connection comes from an address in `USAGE_COUNTRY_TRUSTED_PROXIES`; any other
report counts as unknown. Production Compose sets Caddy's fixed proxy address.
The receiver builds each API candidate from the previous release's service in
the rolling overlay, so a host provisioned before this setting would go on
counting every country as unknown. When the copied service lacks the variable,
the receiver adds the base Compose value `${CADDY_PROXY_IP:-172.30.80.2}`. A
value already set on the host, including an empty one, is kept. Install the
updated receiver first: the setting arrives with the next deployment of a new
revision, not with a retry of the deployed one. After that deployment, check
that the admin dashboard lists real countries rather than only unknown.

Trusting Caddy is only safe while nothing but Cloudflare can set the header.
The bundled Caddyfile removes `CF-IPCountry` from connections whose peer is
outside Cloudflare's ranges. Deployments keep the host's live Caddyfile and
change only service names and the release header, so apply Caddyfile changes
on the host by hand. The filter matches the connection peer. If another reverse
proxy such as Nginx sits in front of Caddy, that proxy is the peer of every
request, and the unchanged filter would remove every country. In that layout,
remove the header at the outer proxy for peers outside Cloudflare, or admit
only Cloudflare at the origin firewall.

## Derived Traditional Chinese

`zh-Hant` remains a readable site/desktop locale, but all external content writes
(including MCP, batch imports, source-language selection and admin corrections)
must use another locale. Valid `zh-CN` text is the only input to Traditional
Chinese. English or other source content must acquire a fresh Simplified Chinese
translation first. Saving or correcting Simplified Chinese regenerates the
Traditional row in the same transaction, with normal cache/page invalidation.
Unchanged input with an intact current-converter receipt skips conversion. Ordinary
deployments and worker restarts never scan historical content for Traditional Chinese;
completed historical backfills need no further action.
Removing or invalidating Simplified Chinese withdraws its derived row.

The repository generator uses the same embedded OpenCC 1.1.9 dictionaries and
conversion code as the server, without an LLM, network call or native dependency:

```sh
node tooling/scripts/derive-traditional.mjs
node tooling/scripts/derive-traditional.mjs --check
```

Interface synchronization and the root frontend build/generation commands run
the generator. The frontend lint gate checks the generated files. Desktop release
notes derive `zh-Hant.md` from `zh-CN.md` when loaded, and CI still registers ten
languages. CI's Traditional notes are checked against the converter then discarded;
the server creates the stored row. MCP has no such assertion exception.

Migration 00102 retires unfinished independent Traditional translation tasks,
fences outstanding leases, and creates `derived_traditional` receipts. It does
not drop historical completed tasks or language rows. After the normal CI gates
and a database backup, explicitly run the backfill command only for a converter
upgrade or historical data repair. It scans pages of 128 candidates, one
object per transaction; retries are idempotent. Invalid derived content (including
length expansion beyond field limits) is skipped and counted as `<entity>:failed`;
later rows continue. Correct the source and rerun the backfill to retry these rows.
Infrastructure failures exit with a nonzero status; inspect the failure and explicitly
rerun the command. Receipts skip already-derived objects, but each invocation scans
candidates again; there is no persisted scan cursor or automatic restart.
The first prior row (including manual text), Simplified content hash, converter
version and latest generated row are retained. Missing/stale Simplified text is
not translated from English by the converter. Unpublished article revisions are
handled when published, not exposed by the backfill.

The server image also provides an explicit preview/apply command (credentials
come only from the deployment environment):

```sh
/traditional-backfill             # rolls back each preview transaction
/traditional-backfill --apply     # explicit, idempotent backfill
```

For rollback, stop the new worker and quiesce content writes first. Preview with
`/traditional-backfill --rollback`, then use `--rollback --apply` to restore only
rows still matching their last generated snapshot; conflicts preserve later
edits. Deleted parents are counted as conflicts, without stopping later restores.
The rollback receipt is retained. Switch back to the prior verified image
before restarting workers. New content writes or an explicit backfill using the new
converter can regenerate Traditional Chinese; worker startup alone does not.
Do not automatically reopen retired translation tasks.

Dictionary upgrades require reviewing `internal/traditional/data/upstream.json`,
updating its checksums and the converter version, regenerating language packs,
and running converter, migration/rollback, interface replay and write-guard tests.
Deploy and verify the new converter, then explicitly preview and apply the historical
backfill once old application instances have stopped. New writes use the new converter
immediately; deployment itself does not start a backfill.
The data license and distribution notices are included in the normal inventory.

Proof-backed background-item descriptions and collection setup criteria also derive
from Simplified Chinese on save and during backfill. Only their prose is converted;
paths, item types and evidence (including validity) are copied unchanged. Their
receipts participate in the same preview and conditional rollback commands.
Restoring an archived article or reverting to an older published revision schedules
its translations and derives Traditional Chinese after the revision becomes live.

After a completed rollback, the next derivation starts a new backup cycle using
the then-current Traditional row, including any intervening manual changes.
Repeated derivations within an active cycle preserve that cycle's first backup.

A rollback receipt whose original and generated states are both absent completes
normally when the row is still absent. A newly created row remains a conflict.
Code literals are protected using a CommonMark AST (including quote/list containers
and indented blocks); compatibility tests compare code tokens with the UI's
markdown-it parser.

Markdown conversion edits only AST prose segments, preserving the remaining source
bytes. This includes complete fences, inline code delimiters, link destinations
and reference definitions. Implicit reference labels remain unchanged because they
are lookup keys; ordinary prose and explicit link labels are converted.

## SEO demand and delivery recovery

Migration 00103 adds nullable, localized `seo_title` and `seo_description` to
categories and collections. Empty metadata uses the web's existing defaults;
existing translation fingerprints remain valid until metadata is authored.
Admin, public API, MCP models and web rendering must ship with the matching schema.

Migration 00103 also requeues the latest dead URL receipt for the specific legacy
purge-429 or dependencies robots-mismatch failures. It preserves newer receipts
and active work. Cached API dependency decisions are invalidated before recovered
jobs run, and the web release purge refreshes HTML. Empty dependencies pages use
the server's noindex/canonical decision and their obsolete announcements finish
without contacting search engines. Dependencies pages remain outside the sitemap.

Purge requests share the persisted 12-second interval across workers and release
purges. Capacity waits and upstream 429 responses defer delivery without consuming
attempts; `Retry-After` extends the shared deadline (one minute if absent/invalid).
Other failures retain exponential retries. Recovered delivery receipts are not
reverted by the down migration, which only removes the new metadata columns.

Article translation callers should use `article_get.published.id` as the article
translation reference, not the article ID or the revision number. Public request failure
logs include request ID, route, fixed operation stage, error types and classified
causes/SQLSTATE, without copying raw database or upstream error payloads.

## SEO automation removal (migrations 00109–00111)

The server no longer runs SEO operations itself. OpenSEO finds problems and measures
results, an agent plans the work, and the OpenNavo MCP reads and edits site content.
The server keeps technical SEO only: page decisions (`seo.DecidePage`), page states and
sitemaps (`seo:pages`), robots, structured data, and the URL change feed (cache refresh,
Cloudflare purge, IndexNow).

- Migration 00109 adds per-app editorial switches for alternatives and uninstall pages
  (`package_intent_pages`), backfilled from the pages the keyword ledger had opened, and
  optional per-language overview titles and descriptions (`package_seo_overrides`).
  `pages.intentPagesEnabled` stays the global switch; the content thresholds still apply.
- Migration 00110 renames the write-safety tables (`agent_write_controls`,
  `agent_write_events`, `entity_revisions`, `evidence_snapshots`), moves the retired
  engine tables into the `seo_archive` schema, drops the stored Search Console, Bing and
  audit credentials, and replaces the `seo:*` agent permissions with `site:index:view`.
  The retired job types (`seo:gsc`, `seo:inspect`, `seo:bing`, `seo:audit`,
  `seo:opportunities`, `seo:evaluate`, `seo:experiments`) are acknowledged and discarded.
- Migration 00111 gives probe receipts a fresh retry budget when they failed only
  because of the two problems fixed in this release (below). Dead receipts restart from
  `pending`; other errors, active leases and URLs with newer receipts are left alone.

Migration 00110 stays compatible with the previous release for one version, because
rollouts migrate first and replace the API replicas and the worker afterwards. The renamed
and archived tables keep same-named views in `public`, the `seo_settings.automation`
columns stay, `seo_provider_settings` is archived with its credentials cleared and disabled,
token permissions accept both the old and the new codes, OAuth client registrations keep
their old scopes (mapped when read), and the new per-app intent page and SEO tables have no
foreign keys yet (orphans are removed by the daily cleanup). The previous image therefore
keeps working on the new schema, and redeploying it is a complete rollback; `migrate down`
is not needed. Only the new code ignores these leftovers. The next release drops the views,
the two columns and `seo_provider_settings`, tightens the permission check and adds the
foreign keys.

00110 sets `lock_timeout` to five seconds and drops the archived tables' foreign keys to
`packages` and `admin_users` last, so the exclusive lock on those tables lasts only until
the commit. If a long query holds them, the migration fails without changes and the rollout
stops with the old release serving; retry the deploy.

Deploy the API and worker before the MCP: the new MCP tools call the new endpoints.
Pause agent SEO jobs during the deploy and switch them to the new tools afterwards.
Nothing reads `seo_archive` after the next release; once its data is no longer wanted,
drop it with `DROP SCHEMA seo_archive CASCADE`.

### Public probe before IndexNow

Before announcing a URL, the worker fetches the public page and compares it with the
page decision. Robots are compared by meaning: the meta tags (`robots`, `googlebot`,
`bingbot`) and `X-Robots-Tag` headers must allow exactly the decision's indexing and
link following; preview controls such as `max-image-preview` are ignored. Canonicals
are compared as URLs. A mismatch records both the expected and the rendered values.

The web sheds low-priority probes under load with `503`, `Retry-After` and an
`X-OpenNavo-Load-Shed: <level>` header. Such responses and any `429` defer the receipt
until the shared probe cooldown ends without spending a retry. Other `5xx` responses and
network errors remain failures with exponential retries. The settings page and the
agent's site settings show the change-feed backlog: undelivered announcements, the
oldest one, unresolved dead receipts from the last 30 days, the probe cooldown and
consecutive shed probes. An oldest announcement older than a day or any dead receipt
needs attention.

### Traditional Chinese wording (converter v5)

Converter `opencc-data-1.1.9-s2twp-v5` applies OpenNavo's Taiwan wording
(`internal/traditional/data/opennavo-terms.json`: 權限, 登入項目, 選單列, 垃圾桶, 帳號 …)
after OpenCC, to prose only, for server-side content as well as the repository's interface
files. New writes use this converter immediately. Untouched historical rows are converted
only when an operator explicitly runs `/traditional-backfill --apply`, with limits: objects whose
receipt names another converter at `TRADITIONAL_BACKFILL_OBJECTS_PER_SECOND` (default 20),
and rows actually rewritten at `TRADITIONAL_BACKFILL_WRITES_PER_MINUTE` (default 30).
Text that comes out the same only has its `derived_traditional` receipt renewed: no row
write, revision, page refresh, cache invalidation or URL notification. A rewritten row
refreshes its pages and announces its URLs like an edit; rewritten background-item
descriptions and collection criteria share one full cache clear per minute. The catalog
lock is released between objects. Explicitly rerunning an interrupted command scans
candidates again and uses receipts to skip completed derivations.

The command writes progress to stderr (`processed`, `stamped`, `written`, `failed`,
`pending`, `remaining`, `eta`) and final per-entity counts as JSON to stdout. Inspect
`<entity>:failed` counts even after a successful exit, correct invalid source content,
and explicitly rerun if needed. Budget about N objects ÷ 20 per second, plus W rewritten
rows ÷ 30 per minute, excluding scan overhead for already-current receipts. Set limits
in the command's environment before starting it; preview and apply use the same limits.
Restarting the ordinary worker does not start or resume a historical backfill.

### Backfill historical responsive images

The offline `assets-backfill` command fills missing WebP renditions for existing
`icon` and `screenshot` assets. It uses the same image processor, crop geometry and
content-hash naming as uploads: responsive widths 64/128/256, plus screenshot
thumbnails 318×200 and 636×400. It reads the stored `original` object, falling back
to the primary normalized object when the manifest has no original. Assets from
before manifests were introduced are supported. Covers are excluded.

Use a worker image containing this command after the normal release checks have
passed. The existing `/opennavo` binary supports it directly; no extra executable,
shell, worker restart, schema migration or credential arguments are needed.

Set `WORKER` to the existing worker container name first. It has to be a variable
and not an angle-bracket placeholder written into the commands: the shell reads a
bare `<name>` in a command position as an input redirect, so `docker exec -it
<worker-container> /opennavo ...` runs `docker exec -it` with no container and no
subcommand, then fails on a missing file. `sh -n` accepts it, so nothing catches
this before it runs.

```sh
# The compose project prefixes the service name; `docker ps` shows the exact value.
WORKER=$(docker ps --filter label=com.docker.compose.service=worker --format '{{.Names}}')
[ -n "$WORKER" ] || { echo "no worker container found; start the stack first"; exit 1; }

# Default: read-only manifest preview. Reports total pending, attempts at most 50.
docker exec -it "$WORKER" /opennavo assets-backfill --dry-run --limit 50

# Small first batch while other backfills are active.
docker exec -it "$WORKER" /opennavo assets-backfill --apply --kind icon --limit 50 --rate 0.5 --concurrency 1

# Continue icons, then screenshots; monitor the existing worker and host load.
docker exec -it "$WORKER" /opennavo assets-backfill --apply --kind icon --rate 0.5 --concurrency 1
docker exec -it "$WORKER" /opennavo assets-backfill --apply --kind screenshot --rate 0.5 --concurrency 1
```

Omit `--kind` to process both kinds in ID order. `--limit 0` (default) attempts all
pending candidates in the initial snapshot. `--rate` is the global start rate in
assets per second, including failures, across all workers; default 2, concurrency
default 1. The process also limits Go CPU parallelism to the requested concurrency.
Keep concurrency at 1 on the two-vCPU host, especially while Traditional Chinese
backfill or page hashing is running. Increase the rate only after observing a small
batch and adequate CPU/memory headroom. The rate is an upper bound: image conversion
and object-storage latency can make processing slower.

For approximately 12,700 assets, the rate-only lower bounds are 1h46m at 2/s,
3h32m at 1/s, or 7h04m at 0.5/s. Allow extra time for conversion, storage, database
contention and retries; use the measured `eta` after the first batch. Dry-run only
checks manifests; it does not download or validate image contents, and does not
predict conversion speed or discover corrupt/missing source objects.

Use the interactive `docker exec -it` form and press Ctrl-C to stop this command,
leaving the worker running. The command handles SIGINT/SIGTERM, cancels queued work
and rolls back an incomplete asset transaction; an image conversion already running
must return before cleanup finishes. It exits 130 when canceled. Avoid detached
`docker exec -d` or stopping the worker container to pause this task. Resume with the
same command: completed manifests are excluded, incomplete/failed assets are retried,
and already-uploaded content-hash objects are reused. There is no separate checkpoint
file. A failed original read is reported for repair; fallback is used when there is
no original entry, not to hide a broken original object.

Progress includes `processed`, `written` (assets), `files` appended, `skipped`
(no additions), `deferred` (changed source or unmatched prepared renditions),
`failed`, `remaining` (attempts left in this invocation),
`pending` (missing manifests including failures and assets beyond `--limit`) and
`eta` for this invocation. Dry-run leaves `pending` unchanged. Failed assets log an
ID and sanitized stage/reason; one failure does not stop later IDs. Exit 1 means a
fatal error or at least one failed asset. Deferred assets log `skipped_reason`
and `retry=next_run` without counting as failures; rerun after concurrent edits settle.
After fixing failures or retrying deferred assets, verify `pending=0`. Repeated small
limits retry failures first, so increase the limit when those IDs otherwise consume
the entire batch. Logs never include credentials or
signed URLs.

Reading the source, converting images and uploading objects happen outside any
database transaction. Only the final source/manifest recheck and JSONB append take a
short row lock (the two-minute asset deadline and five-second row-lock wait remain).
The append merges only renditions still missing, skipping files another process has
already added. If the original or primary source identity changed, the prepared files
are not published. Missing variants with no matching prepared file are left for the
next run and logged. Existing manifest entries, unknown metadata, asset IDs and
primary URLs are preserved. A failed upload does not publish its prepared files.
Objects uploaded before cancellation/database failure may remain unreferenced until
the next run; retry reuses them without overwriting existing keys. Files prepared
against a source that has since changed can remain unreferenced; this command does
not delete them.
No `catalog_changes`, outbox notifications, IndexNow requests, or Cloudflare purges
are created. A second completed run performs no image reads, uploads or asset writes.

API caches expire naturally: home 5 minutes; package details, related packages,
dependencies and suggestions 10 minutes; rankings and category trees 30 minutes;
browse pages fresh for 30 minutes and retained for at most one hour. The API Redis
backend also caps every entry at one hour. Application/list HTTP responses default
to `max-age=60, s-maxage=300, stale-while-revalidate=600` (search/suggestions: 30
seconds), with ETags derived from the response body. Normal API invalidation uses
`cache:invalidate` pub/sub and `c:*` scopes; this backfill does not publish it because
these TTLs are bounded. Web Redis (up to 24 hours) and edge HTML (up to two days)
will pick up the new manifests naturally. Cache layers can refill from an older
upstream response, so these per-layer bounds are not a strict end-to-end deadline.
