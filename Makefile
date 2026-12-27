# SPDX-License-Identifier: GPL-2.0

KVER ?= $(shell uname -r)
KDIR ?= /lib/modules/$(KVER)/build
KBUILD := $(MAKE) -C $(KDIR) M=$(CURDIR)/src

.PHONY: all test unit vm lint install uninstall clean

all:
	$(KBUILD) modules

test: unit vm

unit:
	@mkdir -p build
	rustc --edition 2021 -D warnings --test -o build/unit src/protocol.rs
	./build/unit -q

vm: all
	KVER=$(KVER) tests/vm.sh

lint:
	rustfmt --check --edition 2021 --config-path $(KDIR)/.rustfmt.toml \
		src/hid_gamesir_g7_pro_8k.rs tests/vm.rs
	touch src/hid_gamesir_g7_pro_8k.rs
	$(KBUILD) CLIPPY=1 modules

install:
	$(KBUILD) modules_install

uninstall:
	$(RM) /lib/modules/$(KVER)/updates/hid_gamesir_g7_pro_8k.ko
	depmod $(KVER)

clean:
	$(KBUILD) clean
	$(RM) -r build
