-- +goose Up
-- Bing Webmaster Tools (2026-12-21) lists these pages as important (missing from sitemaps or
-- carrying significant Chinese/Bing search traffic) while their global Homebrew installs_30d rank
-- falls outside the non-English top-500 gate. Setting index_override='index' keeps every open
-- published language indexable, in hreflang and listed in sitemaps without reopening unranked
-- long-tail translations. Editors' explicit index or noindex decisions are preserved: only rows
-- still on 'auto' change.
-- +goose StatementBegin
WITH bing (token) AS (VALUES
 ('beatunes'), ('bit-slicer'), ('chatgpt-classic'), ('companion'), ('connectmenow'),
 ('discord@canary'), ('ego-lite'), ('fontcreator'), ('kdocs'), ('kero'),
 ('keysmith'), ('macgesture'), ('maczip'), ('materialcraft'), ('meta-vr-developer-hub'),
 ('netlogo'), ('netspot'), ('nutstore'), ('obelisk'), ('osu@tachyon'),
 ('phocus'), ('phosphene'), ('presentify'), ('prism'), ('qoder'),
 ('rode-central'), ('slicer'), ('sogouinput'), ('topaz-video'), ('tor-browser@alpha'),
 ('wootility'), ('workbuddy-ai'), ('wrike'), ('yandex'), ('youtube-to-mp3')
)
INSERT INTO package_meta (package_id, index_override, index_override_reason, index_override_at)
SELECT p.id,
       'index',
       'Bing Webmaster SEO report 2026-12-21: important localized page outside global top-500',
       now()
FROM packages p
JOIN bing b ON b.token = p.token
WHERE p.removed_at IS NULL
ON CONFLICT (package_id) DO UPDATE
SET index_override = EXCLUDED.index_override,
    index_override_reason = EXCLUDED.index_override_reason,
    index_override_at = EXCLUDED.index_override_at
WHERE package_meta.index_override = 'auto';
-- +goose StatementEnd

-- The sitemap snapshot cache is keyed by the settings revision; bump it so the new overrides are
-- visible before the next deploy or cache expiry.
UPDATE seo_settings SET revision = revision + 1, updated_at = now() WHERE id = true;

-- +goose Down
-- +goose StatementBegin
WITH bing (token) AS (VALUES
 ('beatunes'), ('bit-slicer'), ('chatgpt-classic'), ('companion'), ('connectmenow'),
 ('discord@canary'), ('ego-lite'), ('fontcreator'), ('kdocs'), ('kero'),
 ('keysmith'), ('macgesture'), ('maczip'), ('materialcraft'), ('meta-vr-developer-hub'),
 ('netlogo'), ('netspot'), ('nutstore'), ('obelisk'), ('osu@tachyon'),
 ('phocus'), ('phosphene'), ('presentify'), ('prism'), ('qoder'),
 ('rode-central'), ('slicer'), ('sogouinput'), ('topaz-video'), ('tor-browser@alpha'),
 ('wootility'), ('workbuddy-ai'), ('wrike'), ('yandex'), ('youtube-to-mp3')
)
UPDATE package_meta m
SET index_override = 'auto', index_override_reason = NULL, index_override_at = NULL
FROM packages p
JOIN bing b ON b.token = p.token
WHERE m.package_id = p.id
  AND m.index_override = 'index'
  AND m.index_override_reason = 'Bing Webmaster SEO report 2026-12-21: important localized page outside global top-500';
-- +goose StatementEnd

UPDATE seo_settings SET revision = revision + 1, updated_at = now() WHERE id = true;
