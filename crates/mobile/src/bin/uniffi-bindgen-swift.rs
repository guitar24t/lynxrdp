//! `cargo run -p lynxrdp-mobile --features bindgen --bin uniffi-bindgen-swift
//! -- <library> <out-dir> --swift-sources --headers --modulemap ...`:
//! UniFFI's Swift generator, pinned to the UniFFI version the library was
//! built with, which is the only one guaranteed to read its metadata.
fn main() {
    uniffi::uniffi_bindgen_swift()
}
