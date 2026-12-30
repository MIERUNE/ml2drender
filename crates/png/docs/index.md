---
okf_version: "0.3"
title: ml2d-png knowledge bundle
description: Implementation notes and performance measurements for the PNG codec.
license: BSD-3-Clause
---

# Guides

* [How ml2d-png works](README.md) covers the codec, resource limits and local checks.

# Measurements

* [PNG encoding](measurements/encoding.md) compares compression time and file size.
* [PNG decoding](measurements/decoding.md) compares time to produce RGBA8 pixels.
* [Earlier PNG encoder experiments](measurements/encoder-history.md) traces the first prototype, SIMD, Huffman tables and changed-pixel masks.
