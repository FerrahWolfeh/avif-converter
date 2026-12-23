pkgname=avif-converter-git
pkgver=2.0.0
pkgrel=1
source=("git+https://github.com/FerrahWolfeh/avif-converter.git")
sha256sums=('SKIP')
pkgdesc='Custom avif image converter made with Rust'
arch=('i686' 'x86_64' 'armv7h' 'aarch64')
license=('GPL-3.0-only')
depends=('dav1d' 'gcc-libs')
makedepends=('cargo' 'git' 'nasm' 'pkgconf')

build () {
  cd "$srcdir/avif-converter"

  if [[ $CARCH != x86_64 ]]; then
    export CARGO_PROFILE_RELEASE_LTO=off
  fi

  cargo build --release --target-dir target
}

package() {
  cd "$srcdir/avif-converter"

  strip target/release/avif-converter

  install -Dm755 target/release/avif-converter "${pkgdir}/usr/bin/avif-converter"

  local share="${pkgdir}/usr/share"
  install -d "$share/bash-completion/completions" "$share/zsh/site-functions" \
    "$share/fish/vendor_completions.d"
  target/release/avif-converter completions bash >"$share/bash-completion/completions/avif-converter"
  target/release/avif-converter completions zsh >"$share/zsh/site-functions/_avif-converter"
  target/release/avif-converter completions fish >"$share/fish/vendor_completions.d/avif-converter.fish"
  target/release/avif-converter manpages "$share/man/man1"
}
