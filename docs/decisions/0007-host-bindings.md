---
type: ADR
title: "ADR 0007. Keep rendering semantics consistent across host bindings"
status: stable
---

# ADR 0007. Keep rendering semantics consistent across host bindings

Accepted on 2026-12-25

## Context

The Wasm and Node.js packages share a TypeScript API. Python uses an async interface and the experimental Swift package uses a C ABI. These hosts have different ownership, cancellation and scheduling rules.

## Decision

Keep parsing, style evaluation, geometry and rendering in the shared Rust core. Bindings translate data and errors, manage native handles and expose host-appropriate concurrency. Hosts drive the [resource exchange](0001-pure-rust-sans-io-core.md), including request deduplication and cancellation.

For operations supported by multiple hosts, use the same interpretation of views, tile bounds, pixel ratio, resource failures and output dimensions. Use the Wasm API as a reference for shared behavior. Document feature availability separately for each host. A new session feature can ship in one binding while the others retain their existing capabilities.

## Alternatives and consequences

Identical method signatures would impose JavaScript conventions on Python and Swift. Independent implementations of projection or layout would create multiple sources of rendering behavior. Share adapters where practical and test the observable contract elsewhere.

For a shared feature, replay the same style, resource bytes, view and state. Compare requests, dimensions, errors and decoded pixels. Use `pnpm test:parity` for Node.js and Wasm. Record Python and Swift coverage separately. For interactive APIs also check [presentation and query timing](../issues/interactive-map-api.md).
