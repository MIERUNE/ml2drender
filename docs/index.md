---
okf_version: "0.3"
title: ml2drender knowledge bundle
description: Renderer design proposals, integration studies, and measurements of rendering performance and image quality.
license: BSD-3-Clause
---

# Guides

This bundle follows the latest published [Open Knowledge Format specification](https://github.com/open-knowledge-format/open-knowledge-format/blob/main/SPEC.md). The `okf_version` field identifies the version used by these records. See [Maintaining the records](README.md#maintaining-the-records) for upgrades.

* [ml2drender documentation](README.md) - Find the project documentation and the origins of the reports.
* [ml2drender reports and tools](measurements/README.md) - Browse measurements, image comparisons, and reproduction tools.
* [Renderer integration](measurements/integration/README.md) - Trace style evaluation from decoded tiles to rendered frames.

# Architecture decisions

* [ADR 0001](decisions/0001-gl-js-compatible-defaults-and-quality-options.md) - Keep GL JS-compatible rendering by default and add opt-in quality options.

# Open design issues

* [Issue index](issues/README.md) - Find open questions, the next checks, and supporting measurements.
