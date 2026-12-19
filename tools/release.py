#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 Ja4e
# SPDX-License-Identifier: AGPL-3.0-or-later

"""Build, validate and publish an ASHA Manager GitHub release.

Run from anywhere in the checkout:

    python3 -B tools/release.py --skip-tests --notes-file notes.md
    python3 -B tools/release.py --version 0.0.2 --dry-run
    python3 -B tools/release.py --tag v0.0.1 --update-existing --skip-tests

What it does by default:
  1. reads the version from asha-rust/Cargo.toml (or --version) and uses
     tag v<version>; fails if the tree is dirty or HEAD is not on remote main;
  2. runs the release gates: cargo fmt, documentation/registry/config/CLI
     validators, hierarchy check, and the workspace test suite (required
     display/live-PipeWire mode when the host can supply them);
  3. builds the locked release binaries, compiles PO catalogs into a
     temporary artifact directory, and builds the deb + AppDir tar.gz
     (plus AppImage when linuxdeploy is available);
  4. builds and validates ASHA-release.zip with make_release_archive.sh;
  5. creates (or with --update-existing updates) the GitHub release with
     the GitHub API and uploads the source archive + compiled packages.

Authentication: GITHUB_TOKEN / GH_TOKEN, or the github.com credential from
`git credential fill` (the same stored credential `git push` uses). No gh
CLI or third-party Python package is required.

Generated packages are written to a temporary artifact directory, never
the checkout's dist/ directory (dist/ is ignored and is not committed).
Pass --artifacts-dir DIR to keep them, or --skip-build with --artifacts-dir
to publish artifacts built earlier.
"""
from __future__ import annotations

import argparse
import json
import mimetypes
import os
import re
import shutil
import subprocess
import sys
import tempfile
import urllib.error
import urllib.parse
import urllib.request
import uuid
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CARGO_TOML = ROOT / 'asha-rust' / 'Cargo.toml'


class ReleaseError(RuntimeError):
    pass


def run(cmd, cwd=None, env=None):
    printable = ' '.join(str(c) for c in cmd)
    print(f'$ {printable}', flush=True)
    subprocess.run(cmd, cwd=str(cwd or ROOT), env=env, check=True)


def read_workspace_version() -> str:
    section = None
    for line in CARGO_TOML.read_text(encoding='utf-8').splitlines():
        m = re.match(r'^\s*\[([^\]]+)\]\s*$', line)
        if m:
            section = m.group(1).strip()
            continue
        if section == 'workspace.package':
            m = re.match(r'^\s*version\s*=\s*"([^"]+)"\s*$', line)
            if m:
                return m.group(1)
    raise ReleaseError(f'could not find [workspace.package] version in {CARGO_TOML}')


def check_static_package_versions(version: str):
    checks = [
        (ROOT / 'packaging/deb/DEBIAN/control', r'^Version:\s*(\S+)'),
        (ROOT / 'packaging/rpm/asha-manager.spec', r'^Version:\s*(\S+)'),
        (ROOT / 'packaging/snap/snapcraft.yaml', r'^version:\s*"([^"]+)"'),
        (ROOT / 'packaging/meta/appdata.xml', r'<release version="([^"]+)"'),
    ]
    bad = []
    for path, pattern in checks:
        m = re.search(pattern, path.read_text(encoding='utf-8'), re.M)
        found = m.group(1) if m else None
        if found != version:
            bad.append(f'{path.relative_to(ROOT)}: {found!r} != {version!r}')
    if bad:
        raise ReleaseError(
            'workspace version does not match static packaging metadata:\n  '
            + '\n  '.join(bad)
        )


def git_output(*args: str) -> str:
    p = subprocess.run(['git', *args], cwd=ROOT, text=True, capture_output=True)
    if p.returncode:
        raise ReleaseError(f"git {' '.join(args)} failed: {p.stderr.strip()}")
    return p.stdout.strip()


def check_git_state(args):
    status = git_output('status', '--porcelain')
    if status and not args.allow_dirty:
        raise ReleaseError(
            'working tree is dirty; commit/stash changes or pass --allow-dirty:\n' + status
        )
    commit = git_output('rev-parse', 'HEAD')
    if not args.allow_unpushed:
        try:
            remote_main = git_output('ls-remote', 'origin', 'refs/heads/main').split()
            remote_sha = remote_main[0] if remote_main else ''
        except ReleaseError:
            remote_sha = ''
        if remote_sha != commit:
            raise ReleaseError(
                f'HEAD {commit} is not pushed to origin/main ({remote_sha or "missing"}); '
                'push first or pass --allow-unpushed'
            )
    return commit


def detect_repo(cli_repo: str | None) -> str:
    if cli_repo:
        return cli_repo
    url = git_output('remote', 'get-url', 'origin')
    m = re.search(r'github\.com[:/]([^/]+/[^/.]+?)(?:\.git)?$', url)
    if not m:
        raise ReleaseError(f'cannot derive GitHub repository from origin URL: {url}')
    return m.group(1)


def resolve_token() -> str | None:
    for name in ('GITHUB_TOKEN', 'GH_TOKEN'):
        value = os.environ.get(name, '').strip()
        if value:
            return value
    try:
        p = subprocess.run(
            ['git', 'credential', 'fill'],
            input='protocol=https\nhost=github.com\n\n',
            text=True,
            capture_output=True,
            cwd=ROOT,
            timeout=30,
        )
    except (OSError, subprocess.TimeoutExpired):
        return None
    if p.returncode != 0:
        return None
    values = dict(line.split('=', 1) for line in p.stdout.splitlines() if '=' in line)
    token = values.get('password', '').strip()
    return token or None


def run_gates(args, version: str):
    run(['python3', '-B', 'tools/example_config.py', '--check'])
    run(['python3', '-B', 'asha-rust/scripts/extract_registry.py', '--verify'])
    run(['python3', '-B', 'tools/doc_check.py'])
    run(['python3', '-B', 'tools/hierarchy_doc.py', '--check'])
    run(['cargo', 'fmt', '--all', '--', '--check'], cwd=ROOT / 'asha-rust')
    if args.skip_tests:
        print('SKIP tests: --skip-tests supplied', flush=True)
        return
    env = dict(os.environ)
    cmd = ['cargo', 'test', '--workspace', '--locked']
    if shutil.which('xvfb-run'):
        env['ASHA_REQUIRE_DISPLAY'] = '1'
        cmd = ['xvfb-run', '-a', *cmd]
    else:
        print('NOTE tests: xvfb-run absent; GUI tests can self-skip on headless hosts', flush=True)
    if shutil.which('pipewire') and shutil.which('wireplumber'):
        env['ASHA_REQUIRE_LIVE_PW'] = '1'
    else:
        print('NOTE tests: PipeWire runtime binaries absent; live-PipeWire suites can self-skip', flush=True)
    run(cmd, cwd=ROOT / 'asha-rust', env=env)


def ensure_external_artifacts_dir(artifact_dir: Path):
    resolved = artifact_dir.resolve()
    if resolved == ROOT or ROOT in resolved.parents:
        raise ReleaseError(
            f'--artifacts-dir {resolved} is inside the checkout; use a path outside '
            'the repository (for example under /tmp) so ASHA-release.zip stays source-only'
        )


def build_artifacts(version: str, artifact_dir: Path):
    ensure_external_artifacts_dir(artifact_dir)
    artifact_dir.mkdir(parents=True, exist_ok=True)
    run(['cargo', 'build', '--release', '--locked', '--bins'], cwd=ROOT / 'asha-rust')
    dist = artifact_dir
    locale = dist / 'locale'
    run(['python3', '-B', 'tools/compile_po.py', '--out', str(locale)])
    env = dict(os.environ, DIST_DIR=str(dist), LOCALE_DIR=str(locale))
    run(['bash', 'packaging/build-deb.sh'], env=env)
    run(['bash', 'packaging/build-appdir.sh'], env=env)
    appdir_tgz = dist / f'ASHA_Manager-{version}-x86_64.AppDir.tar.gz'
    run([
        'tar', '--sort=name', '--owner=0', '--group=0', '--numeric-owner',
        '-C', str(dist), '-czf', str(appdir_tgz), 'AppDir',
    ])
    run(['bash', 'packaging/build-meta.sh'], env=env)
    run(['bash', 'packaging/build-rpm.sh'], env=env)
    run(['bash', 'packaging/flatpak/build-flatpak.sh'], env=env)
    run(['bash', 'packaging/snap/build-snap.sh'], env=env)
    linuxdeploy = os.environ.get('LINUXDEPLOY') or shutil.which('linuxdeploy')
    if linuxdeploy:
        appimage_env = dict(env, LINUXDEPLOY=linuxdeploy)
        try:
            run(['bash', 'packaging/appimage/build-appimage.sh'], env=appimage_env)
        except subprocess.CalledProcessError as e:
            print(
                f'WARN AppImage build failed (exit {e.returncode}); '
                'continuing with the deb and AppDir tarball',
                flush=True,
            )
            for partial in dist.glob('*.AppImage'):
                partial.unlink(missing_ok=True)
    else:
        print('SKIP AppImage: linuxdeploy not found (set LINUXDEPLOY to build one)', flush=True)
    # Source archive: docs + sources only; compiled package outputs live in
    # artifact_dir, which make_release_archive.sh excludes along with dist/.
    archive = dist / 'ASHA-release.zip'
    run(['bash', 'asha-rust/scripts/make_release_archive.sh', str(archive), str(ROOT)])
    return collect_assets(dist, version)


def collect_assets(dist: Path, version: str):
    names = [
        f'asha-manager_{version}_amd64.deb',
        f'ASHA_Manager-{version}-x86_64.AppDir.tar.gz',
        f'ASHA_Manager-{version}-x86_64.AppImage',
        f'asha-manager_{version}-1.x86_64.rpm',
        f'ASHA_Manager_{version}_x86_64.flatpak',
        f'asha-manager_{version}_amd64.snap',
        f'ASHA_Manager_{version}_metadata.tar.gz',
        'ASHA-release.zip',
    ]
    assets = [dist / name for name in names]
    missing = [str(p) for p in assets if not p.is_file() or p.stat().st_size == 0]
    if missing:
        raise ReleaseError('missing expected release artifacts: ' + ', '.join(missing))
    return assets


def default_notes(version: str, asset_names) -> str:
    asset_lines = '\n'.join(f'- `{n}`' for n in asset_names)
    return f"""## ASHA Manager {version}

See `CHANGELOG.md` for the full release details.

### Assets
{asset_lines}

`ASHA-release.zip` is the source/documentation archive and has passed
`check_archive_clean.py`. The `.deb`, AppDir tarball, AppImage, RPM,
Flatpak bundle, Snap, and metadata tarball are compiled/installable
packages built from the same locked release binaries.

### Verification and scope
- Release gates run before publication: `cargo fmt --all -- --check`,
  `tools/example_config.py --check`, `asha-rust/scripts/extract_registry.py --verify`,
  `tools/doc_check.py`, `tools/hierarchy_doc.py --check`, and the workspace
  test suite (unless explicitly skipped); `cargo build --release --locked --bins`.
- Automated tests run against mocked Bluetooth/audio, with live local
  PipeWire and Xvfb where the host provides them; automation is not an
  over-the-air hardware claim. Ignored or self-skipped tests are not
  counted as passed; see `docs/TESTING.md`.

### Hardware validation boundary
- Recorded real-hardware validation remains partial single-aid only
  (one ASHA hearing aid on one Linux/BlueZ/PipeWire host): adapter power
  cycles, BlueZ restart, reconnect retries, shutdown while
  OFF/Connect-pending, and sink streaming with `AudioStatus OK`.
- Not validated: a second aid or combiner with real aids, subjective
  audibility, long-duration hardware soak, and the remaining H5/H6
  hardware gates. No broad production or multi-device hardware claims
  are made. See `docs/HARDWARE_SUPPORT.md`.
"""


def api_request(token: str, method: str, url: str, payload=None, extra_headers=None):
    data = None
    headers = {
        'Authorization': f'Bearer {token}',
        'Accept': 'application/vnd.github+json',
        'User-Agent': 'asha-release-script',
    }
    if payload is not None:
        data = json.dumps(payload).encode('utf-8')
        headers['Content-Type'] = 'application/json'
    if extra_headers:
        headers.update(extra_headers)
    req = urllib.request.Request(url, data=data, headers=headers, method=method)
    try:
        with urllib.request.urlopen(req, timeout=120) as resp:
            return resp.status, resp.read()
    except urllib.error.HTTPError as e:
        body = e.read().decode('utf-8', errors='replace')
        raise ReleaseError(f'GitHub API {method} {url} failed ({e.code}): {body[:800]}') from e


def get_release(token: str, repo: str, tag: str):
    try:
        _, raw = api_request(
            token, 'GET',
            f'https://api.github.com/repos/{repo}/releases/tags/{urllib.parse.quote(tag)}',
        )
        return json.loads(raw)
    except ReleaseError as e:
        if '(404)' in str(e):
            return None
        raise


def upload_asset(token: str, upload_url: str, path: Path):
    boundary = '----asha' + uuid.uuid4().hex
    content = path.read_bytes()
    ctype = mimetypes.guess_type(path.name)[0] or 'application/octet-stream'
    parts = [
        f'--{boundary}\r\nContent-Disposition: form-data; name="name"\r\n\r\n{path.name}\r\n'.encode(),
        f'--{boundary}\r\nContent-Disposition: form-data; name="file"; filename="{path.name}"\r\nContent-Type: {ctype}\r\n\r\n'.encode()
        + content + b'\r\n',
        f'--{boundary}--\r\n'.encode(),
    ]
    data = b''.join(parts)
    url = upload_url.split('{')[0] + '?name=' + urllib.parse.quote(path.name)
    return upload_multipart(token, url, data, boundary)


def upload_multipart(token: str, url: str, data: bytes, boundary: str):
    headers = {
        'Authorization': f'Bearer {token}',
        'Accept': 'application/vnd.github+json',
        'User-Agent': 'asha-release-script',
        'Content-Type': f'multipart/form-data; boundary={boundary}',
        'Content-Length': str(len(data)),
    }
    req = urllib.request.Request(url, data=data, headers=headers, method='POST')
    try:
        with urllib.request.urlopen(req, timeout=300) as resp:
            return json.loads(resp.read())
    except urllib.error.HTTPError as e:
        body = e.read().decode('utf-8', errors='replace')
        raise ReleaseError(f'GitHub asset upload failed ({e.code}): {body[:800]}') from e


def publish(args, version: str, tag: str, commit: str, repo: str, assets, notes: str | None):
    if args.dry_run:
        print(f'DRY RUN: would publish {tag} at {commit} in {repo}')
        print('assets:')
        for asset in assets:
            print(f'  {asset.name} ({asset.stat().st_size} bytes)')
        if notes:
            print('notes provided via --notes-file')
        return None
    token = resolve_token()
    if not token:
        raise ReleaseError(
            'no GitHub token found (set GITHUB_TOKEN/GH_TOKEN or store a github.com git credential)'
        )
    existing = get_release(token, repo, tag)
    if existing and not args.update_existing:
        raise ReleaseError(
            f'release {tag} already exists at {existing.get("html_url")}; '
            'pass --update-existing to replace/add assets'
        )
    if existing:
        release = existing
        if notes is not None:
            _, raw = api_request(
                token, 'PATCH',
                f'https://api.github.com/repos/{repo}/releases/{release["id"]}',
                payload={'body': notes, 'name': args.title or release.get('name')},
            )
            release = json.loads(raw)
        print(f'updating release {tag}: {release["html_url"]}', flush=True)
    else:
        body = notes if notes is not None else default_notes(version, [a.name for a in assets])
        payload = {
            'tag_name': tag,
            'target_commitish': commit,
            'name': args.title or f'ASHA Manager {version}',
            'body': body,
            'draft': args.draft,
            'prerelease': args.prerelease,
        }
        _, raw = api_request(
            token, 'POST',
            f'https://api.github.com/repos/{repo}/releases',
            payload=payload,
        )
        release = json.loads(raw)
        print(f'created release {tag}: {release["html_url"]}', flush=True)

    existing_assets = {a['name']: a for a in release.get('assets', [])}
    for asset in assets:
        old = existing_assets.get(asset.name)
        if old:
            api_request(
                token, 'DELETE',
                f'https://api.github.com/repos/{repo}/releases/assets/{old["id"]}',
            )
            print(f'removed existing asset {asset.name}', flush=True)
        uploaded = upload_asset(token, release['upload_url'], asset)
        print(f'uploaded {uploaded["name"]} ({uploaded["size"]} bytes): {uploaded["browser_download_url"]}', flush=True)
    _, raw = api_request(token, 'GET', f'https://api.github.com/repos/{repo}/releases/{release["id"]}')
    final = json.loads(raw)
    print(f'release ready: {final["html_url"]}')
    for asset in final.get('assets', []):
        print(f'  asset: {asset["name"]} ({asset["size"]} bytes, {asset["state"]})')
    return final


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.split('\n\n')[0])
    parser.add_argument('--version', help='release version (default: workspace Cargo.toml version)')
    parser.add_argument('--tag', help='git tag (default: v<version>)')
    parser.add_argument('--title', help='GitHub release title (default: ASHA Manager <version>)')
    parser.add_argument('--repo', help='GitHub owner/repo (default: parsed from origin)')
    parser.add_argument('--notes-file', type=Path, help='Markdown release notes file')
    parser.add_argument('--skip-tests', action='store_true', help='skip the workspace test suite')
    parser.add_argument('--skip-build', action='store_true',
                        help='reuse artifacts in --artifacts-dir instead of building')
    parser.add_argument('--build-only', action='store_true',
                        help='build/validate artifacts in --artifacts-dir and exit (no GitHub API)')
    parser.add_argument('--artifacts-dir', type=Path,
                        help='keep/read release artifacts in DIR instead of a temporary directory')
    parser.add_argument('--update-existing', action='store_true',
                        help='update an existing release and replace same-named assets')
    parser.add_argument('--draft', action='store_true', help='create a draft release')
    parser.add_argument('--prerelease', action='store_true', help='mark as prerelease')
    parser.add_argument('--dry-run', action='store_true', help='build/validate and print plan only')
    parser.add_argument('--allow-dirty', action='store_true', help='allow a dirty working tree')
    parser.add_argument('--allow-unpushed', action='store_true',
                        help='allow HEAD not pushed to origin/main')
    args = parser.parse_args(argv)

    version = args.version or read_workspace_version()
    if not re.match(r'^\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.-]+)?$', version):
        raise ReleaseError(f'invalid version: {version!r}')
    tag = args.tag or f'v{version}'
    if tag not in (f'v{version}', version):
        raise ReleaseError(f'tag {tag!r} does not match version {version!r} (expected v{version})')
    notes = args.notes_file.read_text(encoding='utf-8') if args.notes_file else None
    repo = None if args.build_only else detect_repo(args.repo)
    commit = check_git_state(args)
    check_static_package_versions(version)

    if args.build_only:
        if not args.artifacts_dir:
            raise ReleaseError('--build-only requires --artifacts-dir DIR')
        run_gates(args, version)
        artifact_dir = args.artifacts_dir.resolve()
        ensure_external_artifacts_dir(artifact_dir)
        artifact_dir.mkdir(parents=True, exist_ok=True)
        assets = build_artifacts(version, artifact_dir)
        print(f'built {len(assets)} artifacts in {artifact_dir}:')
        for asset in assets:
            print(f'  {asset.name} ({asset.stat().st_size} bytes)')
        return 0

    if not args.skip_build:
        run_gates(args, version)

    if args.skip_build:
        if not args.artifacts_dir:
            raise ReleaseError('--skip-build requires --artifacts-dir pointing at existing artifacts')
        artifact_dir = args.artifacts_dir.resolve()
        assets = collect_assets(artifact_dir, version)
        temporary = False
    else:
        if args.artifacts_dir:
            artifact_dir = args.artifacts_dir.resolve()
            ensure_external_artifacts_dir(artifact_dir)
            temporary = False
            artifact_dir.mkdir(parents=True, exist_ok=True)
        else:
            artifact_dir = Path(tempfile.mkdtemp(prefix='asha-release-'))
            temporary = True
        try:
            assets = build_artifacts(version, artifact_dir)
            final = publish(args, version, tag, commit, repo, assets, notes)
        finally:
            if temporary:
                shutil.rmtree(artifact_dir, ignore_errors=True)
        if final is not None:
            return 0
        return 0

    publish(args, version, tag, commit, repo, assets, notes)
    return 0


if __name__ == '__main__':
    try:
        sys.exit(main())
    except ReleaseError as e:
        print(f'release error: {e}', file=sys.stderr)
        sys.exit(1)
