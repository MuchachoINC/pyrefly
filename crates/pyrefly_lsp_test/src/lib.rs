/*
 * Copyright (c) Meta Platforms, Inc. and affiliates.
 *
 * This source code is licensed under the MIT license found in the
 * LICENSE file in the root directory of this source tree.
 */

//! A reusable, in-process harness for driving Pyrefly's language server from
//! tests and benchmarks. [`object_model::LspInteraction`] spawns the server on a
//! thread connected via in-memory channels and exposes a `TestClient` for sending
//! requests/notifications and asserting on responses and diagnostics.
//!
//! This lives in its own crate (rather than inside the `pyrefly` test module) so
//! that both the `lsp_interaction` tests and the `pyrefly` benchmarks — separate
//! compilation units — can share it.

#![warn(unreachable_pub)]

use pyrefly::library::library::library::library as server;

pub mod object_model;
pub mod util;

// Protocol types used by clients of the in-process server.
pub use crate::server::IndexingMode;
pub use crate::server::LspArgs;
pub use crate::server::Message;
pub use crate::server::Notification;
pub use crate::server::Request;
