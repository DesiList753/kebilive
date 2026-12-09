// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Capa segura sobre las APIs de Windows que usa Midulive.
//!
//! Es el equivalente en Windows de `crates/platform` (macOS): todo el código
//! `unsafe` (Win32, COM) vive aquí, tras funciones seguras con cualquier
//! argumento. La aplicación declara `#![forbid(unsafe_code)]`.
//!
//! No imita la API de macOS: cada sistema expone lo suyo y `src/engine`
//! elige la implementación con `cfg`.

#![cfg(windows)]
#![deny(unsafe_op_in_unsafe_fn)]

pub mod aac;
pub mod audio;
pub mod camera;
pub mod capture;
pub mod d3d;
pub mod display;
pub mod frame;
pub mod fs;
pub mod gpu;
pub mod input;
pub mod media;
pub mod ml;
pub mod mf;
pub mod process;
pub mod segment;
pub mod text;
pub mod web;
