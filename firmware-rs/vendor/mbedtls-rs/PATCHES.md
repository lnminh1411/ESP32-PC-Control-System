# mbedtls-rs 0.4.0, patched

`src/cert.rs`: added `Certificate::new_no_copy_chain`, which parses a list of DER certificates in place into one chain with
`mbedtls_x509_crt_parse_der_nocopy`. The root certificates then stay in flash instead of being copied to PSRAM. The checks
during a handshake are the library's own, unchanged. Left out of this copy: `tests/`, `Cargo.lock`.
