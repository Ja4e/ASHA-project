#!/usr/bin/env bash
# Build an RPM from the source tree using packaging/rpm/asha-manager.spec:
# <dist>/asha-manager_<ver>-1.x86_64.rpm (or the native rpmbuild name
# normalised to that canonical release-asset name).
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
DIST="${DIST_DIR:-$ROOT/dist}"
VERSION="$(sed -n 's/^version = "\([^"]*\)"/\1/p' "$ROOT/asha-rust/Cargo.toml" | head -n1)"
[ -n "$VERSION" ] || { echo "could not read workspace version" >&2; exit 1; }
command -v rpmbuild >/dev/null 2>&1 || { echo "rpmbuild not found; install rpm/rpm-build" >&2; exit 1; }
TOP="$(mktemp -d)"
trap 'rm -rf "$TOP"' EXIT
mkdir -p "$TOP/SOURCES" "$TOP/SPECS" "$TOP/BUILD" "$TOP/BUILDROOT" "$TOP/RPMS" "$TOP/SRPMS"
TARBALL="$TOP/SOURCES/asha-manager-${VERSION}.tar.gz"
if git -C "$ROOT" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
  git -C "$ROOT" archive --format=tar.gz --prefix="asha-manager-${VERSION}/" -o "$TARBALL" HEAD
else
  tar --sort=name --owner=0 --group=0 --numeric-owner \
    --exclude='./asha-rust/target' --exclude='./dist' --exclude='./.git' \
    --transform "s|^\./|asha-manager-${VERSION}/|" \
    -C "$ROOT" -czf "$TARBALL" .
fi
sed "s/^Version:.*/Version:        ${VERSION}/; s/^Source0:.*/Source0:        asha-manager-${VERSION}.tar.gz/" \
  "$ROOT/packaging/rpm/asha-manager.spec" > "$TOP/SPECS/asha-manager.spec"
# Do not leak the release script's temp DIST_DIR/LOCALE_DIR into the
# RPM build: compile_po.py must write to the unpacked source tree's
# dist/locale, which %install copies into the package.
env -u DIST_DIR -u LOCALE_DIR rpmbuild --nodeps \
  --define "_topdir $TOP" --define "debug_package %{nil}" \
  -bb "$TOP/SPECS/asha-manager.spec"
RPM_FILE="$(find "$TOP/RPMS" -type f -name '*.rpm' | head -n1)"
[ -n "$RPM_FILE" ] || { echo "rpmbuild produced no .rpm" >&2; exit 1; }
mkdir -p "$DIST"
OUT="$DIST/asha-manager_${VERSION}-1.x86_64.rpm"
cp "$RPM_FILE" "$OUT"
echo "built: $OUT ($(stat -c%s "$OUT") bytes)"
