#!/usr/bin/env bash
set -euo pipefail

die() {
	echo "release: $1" >&2
	exit 1
}

[ $# -eq 1 ] || die "usage: $0 <tag>"

tag=$1
[ -n "$tag" ] || die 'no tag given; nothing was released'

root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)
cd "$root"

version=${tag#v}
pkgver=${version//-/.}

declare -A rust_targets=(
	[x86_64]=x86_64-unknown-linux-gnu
	[aarch64]=aarch64-unknown-linux-gnu
)

declare -A completion_files=(
	[bash]=coxia.bash
	[zsh]=_coxia
	[fish]=coxia.fish
)

host=$(uname -m)
[ -n "${rust_targets[$host]+set}" ] || die "$host is not a released architecture"

manifest_version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)
[ "$manifest_version" = "$version" ] || die "Cargo.toml says $manifest_version, the tag says $version"

export RUSTFLAGS="${RUSTFLAGS:-} -C strip=symbols"
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc

dist="$root/dist"
rm -rf "$dist"
mkdir -p "$dist"

for arch in "${!rust_targets[@]}"; do
	echo "release: building $pkgver for $arch"
	cargo build --release --locked --target "${rust_targets[$arch]}"
done

host_bin="target/${rust_targets[$host]}/release/coxia"
completions="$dist/completions"
mkdir -p "$completions"
for shell in "${!completion_files[@]}"; do
	"$host_bin" completions "$shell" >"$completions/${completion_files[$shell]}"
done

for arch in "${!rust_targets[@]}"; do
	stage="$dist/coxia-$pkgver-$arch"
	install -Dm0755 "target/${rust_targets[$arch]}/release/coxia" "$stage/coxia"
	install -Dm0644 -t "$stage" LICENSE README.md
	install -Dm0644 -t "$stage/docs" docs/*.md
	install -Dm0644 -t "$stage/completions" "$completions"/*
	tar -C "$dist" -czf "$dist/coxia-$pkgver-$arch.tar.gz" "coxia-$pkgver-$arch"
	rm -rf "$stage"
	echo "release: packed coxia-$pkgver-$arch.tar.gz"
done

rm -rf "$completions"
