# Built by Fedora Copr from the source archive `make KAJO_ENGINE=vte source` writes, whose
# vendored crates let it build without a network.
%global debug_package %{nil}

Name:           kajo
Version:        0.3.0
Release:        1%{?dist}
Summary:        Terminal workbench: your shell, and native instruments beside it
# Kajo is MIT; the vendored crates add the rest (cargo metadata --all-features).
License:        MIT AND (MIT OR Apache-2.0) AND (Unlicense OR MIT) AND Apache-2.0 WITH LLVM-exception AND (Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT) AND Unicode-3.0
URL:            https://github.com/yairfalse/kajo
Source0:        %{url}/releases/download/v%{version}/kajo-%{version}.tar.gz

BuildRequires:  cargo >= 1.97
BuildRequires:  rust >= 1.97
BuildRequires:  gcc
BuildRequires:  make
BuildRequires:  pkgconfig(gtk4)
BuildRequires:  pkgconfig(vte-2.91-gtk4)
# The bundled Git plugin runs the system Git.
Requires:       git-core

%description
Kajo is a terminal workbench on GTK 4 and VTE: your shell first, with native
instruments beside it. Plugins add commands to it with one manifest file;
Git and Workflow come with it.

%prep
%autosetup -n kajo-%{version}

%build
make build KAJO_ENGINE=vte CARGO_TARGET_DIR=%{_builddir}/kajo-%{version}/target

%install
make install KAJO_ENGINE=vte PREFIX=%{buildroot}%{_prefix} CARGO_TARGET_DIR=%{_builddir}/kajo-%{version}/target

%files
%license LICENSE
%{_bindir}/kajo
%{_bindir}/kajo-desktop
%{_bindir}/kajo-git
%{_bindir}/kajo-workflow
%{_datadir}/applications/app.kajo.instrument.desktop
%{_datadir}/icons/hicolor/*/apps/app.kajo.instrument.png
%{_datadir}/doc/kajo/

%changelog
* Mon Dec 28 2026 Yair Etziony <154441282+yairfalse@users.noreply.github.com> - 0.3.0-1
- Shortcuts and Ctrl keys work on keyboard layouts without Latin letters.
- Mark a tab when its terminal bell rings while another is showing.
- Show the end of piped build output with kajo view log.

* Tue Dec 22 2026 Yair Etziony <154441282+yairfalse@users.noreply.github.com> - 0.2.1-1
- Refuse agent-marked shared desktop launches and keep focus after closing a split.
- Add worktree reviews to Return with a live diff and saved diagnostics.

* Fri Dec 04 2026 Yair Etziony <154441282+yairfalse@users.noreply.github.com> - 0.2.0-1
- Follow the shell in Git Graph; add Projects and cross-repo review.
- Reopen exact saved diagnostics; improve first-run command discovery.

* Wed Dec 02 2026 Yair Etziony <154441282+yairfalse@users.noreply.github.com> - 0.1.0-1
- First release.
