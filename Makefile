# SPDX-License-Identifier: GPL-2.0

KVER ?= $(shell uname -r)
KDIR ?= /lib/modules/$(KVER)/build
MODPROBE_CONF := /etc/modprobe.d/hid-gamesir-g7-pro-8k.conf
KBUILD := $(MAKE) -C $(KDIR) M=$(CURDIR)/src

.PHONY: all test unit vm buttons lint install uninstall clean

all:
	$(KBUILD) modules

test: unit vm

unit:
	@mkdir -p build
	for file in src/battery_report src/dualshock4 tools/buttons; do \
		rustc --edition 2021 -D warnings --test -o build/$$(basename $$file)-test $$file.rs && \
		build/$$(basename $$file)-test -q || exit 1; \
	done

vm: all
	KVER=$(KVER) tests/vm.sh

buttons:
	@mkdir -p build
	@rustc --edition 2021 -D warnings -O -o build/buttons tools/buttons.rs
	@build/buttons

lint:
	rustfmt --check --edition 2021 --config-path $(KDIR)/.rustfmt.toml \
		src/hid_gamesir_g7_pro_8k.rs tests/vm.rs tools/buttons.rs
	touch src/hid_gamesir_g7_pro_8k.rs
	$(KBUILD) CLIPPY=1 modules

install:
	$(KBUILD) modules_install
	install -D -m 644 modprobe.conf $(DESTDIR)$(MODPROBE_CONF)
	depmod $(if $(INSTALL_MOD_PATH),-b $(INSTALL_MOD_PATH)) $(KVER)

uninstall:
	$(RM) /lib/modules/$(KVER)/updates/hid_gamesir_g7_pro_8k.ko
	$(RM) $(MODPROBE_CONF)
	depmod $(KVER)

clean:
	$(KBUILD) clean
	$(RM) -r build
