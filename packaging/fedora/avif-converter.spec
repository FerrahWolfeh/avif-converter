# Local Fedora package. Built by packaging/fedora/build-rpm.sh from the last
# commit, with the user's rustup toolchain, so cargo/rust are not BuildRequires.

# The binary is stripped and has no debug info: no -debuginfo package.
%global debug_package %{nil}

# build-rpm.sh passes these: ac_version (from Cargo.toml), ac_release ("1" on a
# release tag, "1.<stamp>.g<hash>" otherwise, so that builds sort by commit
# date), ac_commit, and ac_target_dir, a cargo target dir outside the build
# tree, so dependencies stay compiled between builds.
%{!?ac_release: %global ac_release 1}
%{!?ac_target_dir: %global ac_target_dir %{_builddir}/cargo-target}

Name:           avif-converter
Version:        %{ac_version}
Release:        %{ac_release}%{?dist}
Summary:        Convert, inspect and compare images in the AVIF format
License:        GPL-3.0-only AND BSD-2-Clause AND BSD-3-Clause
URL:            https://github.com/FerrahWolfeh/avif-converter
Source0:        %{name}-%{version}.tar.gz

BuildRequires:  gcc
BuildRequires:  nasm
BuildRequires:  pkgconfig(dav1d)
# The comparison window loads these at run time, so rpm can't see them.
Recommends:     libglvnd-egl
Recommends:     libwayland-client
Recommends:     libxkbcommon

%description
avif-converter turns images into AVIF, keeping their metadata, from a terminal
interface or the command line. It shows how an AVIF is coded, compares it with
its source in a window, scores it with SSIMULACRA 2, and understands images
made with ComfyUI.

%prep
%autosetup -p1

%build
# The same binary as a plain `cargo build --release`: Fedora's default flags
# would override the release profile.
unset RUSTFLAGS CFLAGS CXXFLAGS LDFLAGS
export CARGO_TARGET_DIR="%{ac_target_dir}"
# Sources carry the commit's date and cargo goes by dates: a commit older than
# the last build would pass for already built.
built="$CARGO_TARGET_DIR/.built-commit"
if [ "$(cat "$built" 2>/dev/null)" != "%{?ac_commit}" ]; then
    rm -f "$built"
    find . -type f -exec touch {} +
fi
cargo build --release --locked --offline -p avif-converter
echo "%{?ac_commit}" >"$built"

%check
unset RUSTFLAGS CFLAGS CXXFLAGS LDFLAGS
export CARGO_TARGET_DIR="%{ac_target_dir}"
cargo test --release --locked --offline -p avif-converter -p ssimulacra2

%install
bin="%{ac_target_dir}/release/avif-converter"
install -Dpm0755 "$bin" %{buildroot}%{_bindir}/avif-converter
install -dm0755 %{buildroot}%{bash_completions_dir} \
    %{buildroot}%{zsh_completions_dir} %{buildroot}%{fish_completions_dir}
"$bin" completions bash >%{buildroot}%{bash_completions_dir}/avif-converter
"$bin" completions zsh >%{buildroot}%{zsh_completions_dir}/_avif-converter
"$bin" completions fish >%{buildroot}%{fish_completions_dir}/avif-converter.fish
"$bin" manpages %{buildroot}%{_mandir}/man1
# The licences of the code we carry, under names that tell them apart.
mkdir licenses
cp -p LICENSE licenses/
cp -p vendor/rav1e/LICENSE licenses/LICENSE-rav1e
cp -p vendor/rav1e/PATENTS licenses/PATENTS-rav1e
cp -p vendor/ssimulacra2/LICENSE licenses/LICENSE-ssimulacra2
cp -p src/encoders/avif/LICENSE-ravif licenses/
cp -p src/encoders/avif/format/LICENSE-avif-serialize licenses/

%files
%license licenses/*
%doc README.md
%{_bindir}/avif-converter
%{bash_completions_dir}/avif-converter
%{zsh_completions_dir}/_avif-converter
%{fish_completions_dir}/avif-converter.fish
%{_mandir}/man1/avif-converter*.1*
