// SPDX-License-Identifier: Apache-2.0

//! Offline build planning, host-side result verification and isolated execution.

#[cfg(target_os = "linux")]
pub mod container;
pub mod core;
pub mod driver;
#[cfg(target_os = "linux")]
pub mod kvm;
#[cfg(target_os = "linux")]
pub mod local;
pub mod log_phase;
#[cfg(target_os = "linux")]
pub mod runtime;
