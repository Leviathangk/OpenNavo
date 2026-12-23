"""Send build artifacts to a forced-command SSH deployment receiver."""
import base64
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import urllib.error
import urllib.parse
import urllib.request


DEFAULT_WARM_PATHS = [
    '/', '/zh', '/ja', '/es', '/ru', '/download', '/zh/download', '/ja/download',
    '/es/download', '/ru/download', '/apps', '/recent', '/ru/apps', '/es/recent',
    '/apps/airbuild', '/apps/agentide'
]
PUBLIC_WARM_PATH_RE = re.compile(r'/[A-Za-z0-9/_@+.,~:-]*\Z')
# The receiver reads at most MAX_ARCHIVE * 2 bytes from its standard input, so a payload
# above that is rejected on the host with no context. Checking it here names the size.
MAX_PAYLOAD = 80 * 1024 * 1024
OIDC_FETCH_TIMEOUT = 15
PRIVATE_WARM_PREFIXES = ('/api', '/admin', '/agent-api', '/auth', '/oauth', '/login', '/reset', '/callback',
                        '/.', '/_', '/assets', '/icons', '/screenshots', '/sitemap', '/robots')


def load_warm_paths(path=Path('deployment/warm-paths.json')):
    try:
        value = json.loads(path.read_text())
        paths = value.get('paths')
        if not isinstance(paths, list) or any(not isinstance(item, str) for item in paths):
            raise ValueError('paths must be a list of strings')
        if any(not PUBLIC_WARM_PATH_RE.fullmatch(item) or '//' in item or '..' in item or
               re.sub(r'^/(?:zh|zh-hant|ja|es|ru|de|fr|it|pt)(?=/|$)', '', item).startswith(PRIVATE_WARM_PREFIXES) or
               re.search(r'\.(?:ico|png|svg|webp|jpe?g|js|css|xml|txt|json|map|woff2?|ttf)$', item, re.I)
               for item in paths):
            raise ValueError('paths contain a non-public entry')
        return list(dict.fromkeys([*DEFAULT_WARM_PATHS, *paths]))[:66]
    except Exception as error:
        print(f'Warning: warm-paths.json unavailable ({type(error).__name__}); using fixed public paths.', file=sys.stderr)
        return DEFAULT_WARM_PATHS


def fetch_github_oidc_token(audience):
    explicit = os.environ.get('CI_OIDC_TOKEN', '').strip()
    if explicit:
        if len(explicit) > 16384 or any(ch.isspace() or ord(ch) < 0x20 or ord(ch) == 0x7f for ch in explicit):
            raise ValueError('invalid CI_OIDC_TOKEN')
        return explicit
    request_url = os.environ.get('ACTIONS_ID_TOKEN_REQUEST_URL', '').strip()
    request_token = os.environ.get('ACTIONS_ID_TOKEN_REQUEST_TOKEN', '').strip()
    if not request_url or not request_token:
        return ''
    parsed = urllib.parse.urlsplit(request_url)
    if parsed.scheme != 'https' or not parsed.netloc:
        raise ValueError('ACTIONS_ID_TOKEN_REQUEST_URL must use https')
    separator = '&' if parsed.query else '?'
    target = f'{request_url}{separator}audience={urllib.parse.quote(audience, safe="")}'
    req = urllib.request.Request(
        target,
        headers={
            'Authorization': 'Bearer ' + request_token,
            'Accept': 'application/json; api-version=2.0',
        },
        method='GET',
    )
    try:
        with urllib.request.urlopen(req, timeout=OIDC_FETCH_TIMEOUT) as response:
            data = json.loads(response.read(65536))
    except (urllib.error.URLError, TimeoutError, ValueError) as error:
        raise RuntimeError(f'failed to obtain GitHub Actions OIDC token ({type(error).__name__})') from None
    token = data.get('value') if isinstance(data, dict) else None
    if (not isinstance(token, str) or token.count('.') != 2 or len(token) > 16384
            or any(ch.isspace() or ord(ch) < 0x20 or ord(ch) == 0x7f for ch in token)):
        raise RuntimeError('GitHub Actions OIDC endpoint returned an invalid JWT')
    return token


def main():
    os.umask(0o077)
    host, user = os.environ['DEPLOY_HOST'], os.environ['DEPLOY_USER']
    if not re.fullmatch(r'[A-Za-z0-9][A-Za-z0-9.-]*', host) or not re.fullmatch(r'[a-z_][a-z0-9_-]*', user):
        raise ValueError('invalid SSH destination')
    parser = argparse.ArgumentParser()
    parser.add_argument('--desktop-version')
    parser.add_argument('--desktop-register', metavar='FILE')
    parser.add_argument('--desktop-info', metavar='CHANNEL', choices=['stable', 'beta'])
    args = parser.parse_args()
    if sum(value is not None for value in
           (args.desktop_version, args.desktop_register, args.desktop_info)) > 1:
        parser.error('choose one desktop action')
    # Desktop actions run on the production host because Bot Fight Mode challenges
    # runner egress before it reaches api.opennavo.com.
    desktop = bool(args.desktop_version or args.desktop_register or args.desktop_info)
    if args.desktop_register:
        body = json.loads(Path(args.desktop_register).read_text())
        if not isinstance(body, dict) or not isinstance(body.get('version'), str):
            raise ValueError('registration body must be a JSON object with a version')
        if len(json.dumps(body).encode()) > 1024 * 1024:
            raise ValueError('registration body is too large')
        payload = {'action': 'register-desktop', 'version': body['version'], 'body': body}
        audience = os.environ.get('CI_OIDC_AUDIENCE', '').strip() or 'https://admin.opennavo.com'
        ci_token = fetch_github_oidc_token(audience)
        if ci_token:
            payload['ci_token'] = ci_token
    elif args.desktop_info:
        payload = {'action': 'desktop-release-info', 'channel': args.desktop_info}
    elif args.desktop_version:
        payload = {'action': 'publish-desktop', 'version': args.desktop_version}
    else:
        images = {}
        for path in Path('deployment/images').glob('*.json'):
            images.update(json.loads(path.read_text()))
        archive = Path('deployment/admin-dist.tar.gz').read_bytes()
        receiver = Path('ops/github-deploy.py').read_bytes()
        payload = {'sha': os.environ['RELEASE_SHA'], 'run_id': os.environ['GITHUB_RUN_ID'], 'run_attempt': os.environ['GITHUB_RUN_ATTEMPT'],
                   'images': images, 'admin_sha256': hashlib.sha256(archive).hexdigest(),
                   'admin_archive': base64.b64encode(archive).decode(),
                   'registry_token': os.environ['REGISTRY_TOKEN'], 'registry_username': os.environ['REGISTRY_USERNAME'],
                   # The bootstrap fetches these bytes from GitHub by revision and refuses to install
                   # anything that does not hash to this value; the receiver never sees this field.
                   'receiver': os.environ['RELEASE_SHA'], 'receiver_sha256': hashlib.sha256(receiver).hexdigest()}
    if not desktop:
        # `warm_paths` is optional: an older installed receiver ignores this unknown JSON key.
        payload['warm_paths'] = load_warm_paths()
        # The host reads the whole payload with one bound; say so here with the size that
        # exceeded it rather than letting the host fail without context.
        size = len(json.dumps(payload).encode())
        if size > MAX_PAYLOAD:
            raise ValueError(f'deployment payload is {size} bytes, over the {MAX_PAYLOAD}-byte limit')
    with tempfile.TemporaryDirectory() as directory:
        key, known = Path(directory) / 'key', Path(directory) / 'known_hosts'
        key.write_text(os.environ['DEPLOY_SSH_KEY'] + '\n')
        known.write_text(os.environ['DEPLOY_KNOWN_HOSTS'] + '\n')
        sent = subprocess.run(['ssh', '-i', str(key), '-o', 'IdentitiesOnly=yes', '-o', 'BatchMode=yes',
                               '-o', 'StrictHostKeyChecking=yes', '-o', 'UserKnownHostsFile=' + str(known),
                               '-o', 'ConnectTimeout=20', '-o', 'ServerAliveInterval=30', user + '@' + host],
                              input=json.dumps(payload).encode(), check=not desktop,
                              capture_output=desktop, timeout=1500)
        if desktop:
            # The receiver's output is a sanitized status line or the public release JSON.
            if sent.returncode:
                message = sent.stderr.decode(errors='replace').strip()
                raise RuntimeError(message or f'receiver exited {sent.returncode}')
            sys.stdout.write(sent.stdout.decode())
    with open(os.environ['GITHUB_STEP_SUMMARY'], 'a') as summary:
        if args.desktop_register:
            summary.write('Desktop release registered: `' + payload['version'] + '`\n')
            return
        if args.desktop_info:
            return
        if args.desktop_version:
            summary.write('Desktop update published: `' + args.desktop_version + '`\n')
            return
        summary.write('Production deployed and health-checked: `' + payload['sha'] + '`\n')
        for kind, image in sorted(images.items()):
            summary.write(f'- {kind}: `{image}`\n')


if __name__ == '__main__':
    main()
