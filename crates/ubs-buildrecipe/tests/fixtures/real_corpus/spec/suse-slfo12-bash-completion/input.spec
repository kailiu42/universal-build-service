%global flavor @BUILD_FLAVOR@%{nil}
%if "%{flavor}" == "doc"
%define build_core 0
%define build_doc 1
%define nsuffix -doc
%else
%define build_core 1
%define build_doc 0
%endif
%global _name   bash-completion
Name:           %{_name}%{?nsuffix}
Version:        2.12.0
Release:        0
%if %{build_core}
Summary:        Programmable Completion for Bash
License:        GPL-2.0-or-later
%else
Summary:        The Documentation of Programmable Completion for Bash
License:        GPL-2.0-or-later
Provides:       bash-completion:%{_defaultdocdir}/%{_name}/AUTHORS
%endif
URL:            https://github.com/scop/bash-completion/
Source0:        https://github.com/scop/bash-completion/releases/download/%{version}/%{_name}-%{version}.tar.xz
Source1:        bash-completion-rpmlintrc
Patch0:         %{_name}-2.4.patch
Patch1:         tar-completion.patch
Patch3:         FOO-dir-completion-boo905348.patch
Patch4:         qdbus-qt5.patch
Patch5:         ls-completion-boo889319.patch
Patch6:         backtick-completion-boo940835.patch
Patch7:         LVM-completion-bsc946875.patch
Patch8:         respect-variables-boo940837.patch
Patch9:         rm-completion-smart-boo958462.patch
Patch10:        backticks-bsc963140.patch
Patch11:        bash-completion-2.7-unRAR-remove.patch
Patch13:        boo1190929-9af4afd0.patch
Patch14:        bsc1199724-modules.patch
Patch15:        boo1221414-scp.patch
Patch16:        bug1246923.patch
BuildRequires:  libtool
BuildRequires:  pkgconfig
BuildArch:      noarch
%if %{build_doc}
BuildRequires:  cmark
BuildRequires:  libxslt-tools
%endif
%if %{build_core}
Requires:       bash >= 5.1.16
%endif
%description
%if %{build_doc}
%else
%package devel
Summary:        The Configuration of Programmable Completion for Bash
Provides:       bash-completion:%{_datadir}/pkgconfig/bash-completion.pc
%description devel
%endif
%prep
