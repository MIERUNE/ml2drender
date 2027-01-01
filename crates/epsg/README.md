# ml2d-epsg

Look up a numeric EPSG code offline. This workspace crate has no runtime dependencies.

```rust
let json = ml2d_epsg::epsg(6677).unwrap();
let tokyo = ml2d_projection::Projection::parse(&json).unwrap();
let xy = tokyo.forward(139.767, 35.681);
```

`ml2d_epsg::EPSG_CODES` lists the available codes in ascending order. A missing code returns `None`. Supply a tile grid separately for tiles and cameras. The renderer uses coordinates in east, north order and performs no datum transformations.

The [data directory](data) contains one readable PROJJSON file per code, shared with [the JS package](../../packages/ml2drender-epsg/README.md). Cargo runs `build.rs` when these files change. It writes the compressed catalog to `OUT_DIR` using Rust alone. Lookup allocates one string and copies only the fragments needed for that code.

Run `cargo test -p ml2d-epsg` to compare each lookup with its source file and verify that the projection crate can read it. The Python and Swift bindings include the compiled catalog. The core and WASM renderer have no dependency on it.

The definitions were exported from the [EPSG Geodetic Parameter Dataset](https://epsg.org/) v13.108, © IOGP, via PROJ 9.9.1. See the [EPSG terms of use](https://epsg.org/terms-of-use.html).
