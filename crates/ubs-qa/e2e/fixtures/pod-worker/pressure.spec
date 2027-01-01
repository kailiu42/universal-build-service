Name:           @PACKAGE@
Version:        1
Release:        0
Summary:        Disposable per-build Pod resource fixture
License:        MIT
BuildRequires:  gcc

%description
A package build that exercises a Kubernetes build resource limit.

%prep
%setup -q -c -T

%build
case '@CASE@' in
    oom)
        cc -O2 -Wall -Wextra -Werror -x c -o allocate - <<'C'
#include <stdlib.h>

int main(void)
{
    const size_t size = 1024U * 1024 * 1024;
    unsigned char *memory = malloc(size);
    if (!memory)
        return 1;
    volatile unsigned char *pages = memory;
    for (size_t i = 0; i < size; i += 4096)
        pages[i] = 1;
    free(memory);
    return 0;
}
C
        ./allocate
        ;;
    disk)
        # The cold work budget is 2 GiB. Hold the data for kubelet's volume scan.
        dd if=/dev/zero of=ballast bs=1M count=3072 conv=fsync
        sleep 180
        ;;
esac
# Surviving the probe is a fixture failure, not evidence of resource pressure.
exit 1

%install
mkdir -p %{buildroot}%{_datadir}/%{name}
touch %{buildroot}%{_datadir}/%{name}/built

%files
%{_datadir}/%{name}
