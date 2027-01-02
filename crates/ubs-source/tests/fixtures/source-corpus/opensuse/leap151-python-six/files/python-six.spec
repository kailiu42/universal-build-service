#
# spec file for package python-six
#
# Copyright (c) 2017 SUSE LINUX GmbH, Nuernberg, Germany.
#
# All modifications and additions to the file contributed by third parties
# remain the property of their copyright owners, unless otherwise agreed
# upon. The license for this file, and modifications and additions to the
# file, is the same license as for the pristine package itself (unless the
# license for the pristine package is not an Open Source License, in which
# case the license is the MIT License). An "Open Source License" is a
# license that conforms to the Open Source Definition (Version 1.9)
# published by the Open Source Initiative.

# Please submit bugfixes or comments via http://bugs.opensuse.org/
#


%{?!python_module:%define python_module() python-%{**} python3-%{**}}
Name:           python-six
Version:        1.11.0
Release:        0
Url:            http://pypi.python.org/pypi/six/
Summary:        Python 2 and 3 compatibility utilities
License:        MIT
Group:          Development/Libraries/Python
Source:         https://files.pythonhosted.org/packages/source/s/six/six-%{version}.tar.gz
BuildRoot:      %{_tmppath}/%{name}-%{version}-build
BuildRequires:  %{python_module base}
BuildRequires:  python-rpm-macros
%if 0%{?suse_version} > 1110
BuildArch:      noarch
%else
BuildRequires:  python-argparse
Requires:       python-argparse
%endif

%python_subpackages

%description
Six is a Python 2 and 3 compatibility library. It provides utility
functions for smoothing over the differences between the Python
versions with the goal of writing Python code that is compatible on
both Python versions. See the documentation for more information on
what is provided.

%prep
%setup -q -n six-%{version}

%build
%python_build
# due to cyclic requirements between Sphinx and six,
# documentation is build in its own package <hpj@urpla.net>

%install
%python_install

# Run tests in -doc package to avoid dependency loop
# %check
# python test_six.py

%pre
# bsc#1057496 - egg-info changed from directory to file
if [ -d %{python_sitelib}/six-%{version}-py%{python_version}.egg-info ]; then
    rm -r %{python_sitelib}/six-%{version}-%{python_version}.egg-info
fi

%files %python_files
%defattr(-,root,root)
%doc LICENSE README.rst CHANGES
%{python_sitelib}/six.py*
%pycache_only %{python3_sitelib}/__pycache__/*
%{python_sitelib}/six-%{version}-py*.egg-info

%changelog
