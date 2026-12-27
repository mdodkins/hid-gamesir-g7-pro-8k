// SPDX-License-Identifier: GPL-2.0

//! C bindings for HID and power supplies, which the kernel crate lacks.

#![allow(
    clippy::all,
    clippy::ptr_as_ptr,
    clippy::ref_as_ptr,
    clippy::undocumented_unsafe_blocks,
    dead_code,
    improper_ctypes,
    missing_docs,
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    unreachable_pub,
    unsafe_op_in_unsafe_fn
)]

pub(crate) use kernel::bindings::*;
use kernel::ffi::{self, c_void};

// Only ever used through pointers.
type input_dev = c_void;
type thermal_zone_device = c_void;

include!("bindings_generated.rs");
