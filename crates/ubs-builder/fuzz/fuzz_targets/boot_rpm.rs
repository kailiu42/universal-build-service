// SPDX-License-Identifier: Apache-2.0
#![no_main]

use libfuzzer_sys::fuzz_target;
use ubs_builder::kvm::extract::fuzz_project_input;

fuzz_target!(|input: &[u8]| fuzz_project_input(input));
