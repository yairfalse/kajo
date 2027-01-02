# Built from the source archive `make source` writes, whose vendored crates let it build
# without a network, and from the approved engine library for this CPU.
%global debug_package %{nil}
# The engine is Kajo's own: no other package may ask for it.
%global __provides_exclude_from ^%{_prefix}/lib/kajo/
%global __requires_exclude ^libghostty-vt

Name:           kajo
Version:        0.3.0
Release:        1%{?dist}
Summary:        Terminal workbench: your shell, and native instruments beside it
# Kajo is MIT; the vendored crates (cargo metadata --all-features) and the projects in
# the engine (packaging/Ghostty-LICENSE) add the rest.
License:        MIT AND (MIT OR Apache-2.0) AND (Unlicense OR MIT) AND Apache-2.0 WITH LLVM-exception AND (Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT) AND Unicode-3.0 AND BSD-3-Clause AND MIT-open-group
URL:            https://github.com/yairfalse/kajo
Source0:        %{url}/releases/download/v%{version}/kajo-%{version}.tar.gz
Source1:        %{url}/releases/download/v%{version}/libghostty-vt-linux-aarch64.tar.gz
Source2:        %{url}/releases/download/v%{version}/libghostty-vt-linux-x86_64.tar.gz
ExclusiveArch:  aarch64 x86_64

BuildRequires:  cargo >= 1.97
BuildRequires:  rust >= 1.97
BuildRequires:  gcc
BuildRequires:  make
BuildRequires:  pkgconfig(gtk4)
BuildRequires:  pkgconfig(vte-2.91-gtk4)
# The bundled Git plugin runs the system Git.
Requires:       git-core
Provides:       bundled(libghostty-vt) = 1.0.3
Provides:       bundled(highway) = 1.2.0
Provides:       bundled(simdutf) = 9.0.0
Provides:       bundled(uucode) = 0.2.0
Provides:       bundled(wuffs) = 0.4.0

%description
Kajo is a terminal workbench on GTK 4 and Ghostty's terminal engine,
libghostty-vt, which it brings along: your shell first, with native
instruments beside it. Plugins add commands to it with one manifest file;
Git and Workflow come with it.

%prep
%autosetup -n kajo-%{version}
mkdir engine
%ifarch aarch64
tar -xzf %{SOURCE1} -C engine
%else
tar -xzf %{SOURCE2} -C engine
%endif

%build
make build KAJO_ENGINE=ghostty KAJO_VT_LIB_DIR=%{_builddir}/kajo-%{version}/engine CARGO_TARGET_DIR=%{_builddir}/kajo-%{version}/target

%install
make install KAJO_ENGINE=ghostty KAJO_VT_LIB_DIR=%{_builddir}/kajo-%{version}/engine PREFIX=%{buildroot}%{_prefix} CARGO_TARGET_DIR=%{_builddir}/kajo-%{version}/target

%files
%license LICENSE
%{_bindir}/kajo
%{_bindir}/kajo-desktop
%{_bindir}/kajo-git
%{_bindir}/kajo-host
%{_bindir}/kajo-workflow
%{_prefix}/lib/kajo/
%{_datadir}/applications/app.kajo.instrument.desktop
%{_datadir}/icons/hicolor/*/apps/app.kajo.instrument.png
%{_datadir}/doc/kajo/

%changelog
* Sat Jan 02 2027 Yair Etziony <154441282+yairfalse@users.noreply.github.com> - 0.3.0-1
- Terminals use Ghostty's engine, libghostty-vt, which the package contains.
- Shortcuts and Ctrl keys work on keyboard layouts without Latin letters.
- Mark a tab when its terminal bell rings while another is showing.
- Show the end of piped build output with kajo view log.
- Lasting shells keep running when Kajo closes; open them again from the palette.
- Open a web address, file, folder or commit with Ctrl and a click.
- Copy and paste with a right click.
- Name a tab with a double click or a right click on it.
- Show on one page what runs on this machine and on others.
- A new icon.

* Tue Dec 22 2026 Yair Etziony <154441282+yairfalse@users.noreply.github.com> - 0.2.1-1
- Refuse agent-marked shared desktop launches and keep focus after closing a split.
- Add worktree reviews to Return with a live diff and saved diagnostics.

* Fri Dec 04 2026 Yair Etziony <154441282+yairfalse@users.noreply.github.com> - 0.2.0-1
- Follow the shell in Git Graph; add Projects and cross-repo review.
- Reopen exact saved diagnostics; improve first-run command discovery.

* Wed Dec 02 2026 Yair Etziony <154441282+yairfalse@users.noreply.github.com> - 0.1.0-1
- First release.
