# SPDX-License-Identifier: Apache-2.0
Name:           ubs-testsuite-only
Version:        1
Release:        1
Summary:        UBS testsuite-only RPM fixture
License:        Apache-2.0

%description
Runs a check and produces a source RPM without a binary package.

%check
echo ubs-fixture-testsuite-ran
