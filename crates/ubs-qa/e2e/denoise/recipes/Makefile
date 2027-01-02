# SPDX-License-Identifier: Apache-2.0
.PHONY: all clean witness
all: witness ubs-denoise-probe

witness:
	@printf 'denoise-probe tz=%s locale=%s charmap=%s zone=%s cpus=%s jobs=%s cwd=%s\n' \
	  "$${TZ-unset}" "$${LC_ALL:-$${LANG-unset}}" "$$(locale charmap 2>/dev/null || printf unknown)" "$$(date +%z)" \
	  "$$(getconf _NPROCESSORS_ONLN 2>/dev/null || printf unknown)" \
	  "$$(printf '%s' '$(MAKEFLAGS)' | tr ' ' ',')" "$$(pwd)"
	@printf 'denoise-probe affinity='; sed -n 's/^Cpus_allowed_list:[[:space:]]*//p' /proc/self/status

ubs-denoise-probe: probe.o message.o
	$(CC) $(CFLAGS) $(LDFLAGS) -o $@ $^

clean:
	rm -f ubs-denoise-probe probe.o message.o
