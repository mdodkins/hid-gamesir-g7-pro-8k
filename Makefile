# SPDX-License-Identifier: GPL-2.0

.PHONY: unit
unit:
	@mkdir -p build
	rustc --edition 2021 -D warnings --test -o build/unit src/protocol.rs
	./build/unit -q
