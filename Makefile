# SPDX-License-Identifier: GPL-2.0

KVER ?= $(shell uname -r)
KDIR ?= /lib/modules/$(KVER)/build
KBUILD := $(MAKE) -C $(KDIR) M=$(CURDIR)/src

.PHONY: all test unit vm install clean

all:
	$(KBUILD) modules

test: unit vm

unit:
	@mkdir -p build
	rustc --edition 2021 -D warnings --test -o build/unit src/protocol.rs
	./build/unit -q

vm: all
	KVER=$(KVER) tests/vm.sh

install: all
	$(KBUILD) modules_install

clean:
	$(KBUILD) clean
	$(RM) -r build
