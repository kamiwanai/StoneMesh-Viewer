// Small Windows Shell thumbnail provider DLL for StoneMesh Viewer (GLB prototype).
// The COM entry points live in `com`; all parsing/rendering is CPU-only in `core`.
#![allow(non_snake_case)]

mod com;
mod core;
