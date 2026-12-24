---
type: Measurement
title: "Overzoom geometry bounds"
status: stable
---

# Overzoom geometry bounds

The control is 1a8c87b. Follow the [Mercator grid procedure](mercator-margin.md#reproduction) with z14 MVT parents and z18 XYZ children. Use the same local Berlin fixtures, normalized labels, DPR 2, 64 CSS px margin, cacheable responses and zero renderer TTL. Time 15 alternating pairs per condition after two warmup pairs. Positive percentages indicate median paired worker CPU savings.

Three variants were compared with the same control.

- A checks the bounds supplied by the geometry decoder even on the first visit. For a single packed path that also replaces the path-level bounds walk. Inline points are transformed directly.
- B also moves the bounds test to parent integer coordinates by rounding the lower and upper clip edges inward.
- C changes only the first visit to check the decoded bounds.

| Style | CSS px | A | B | C |
| --- | ---: | ---: | ---: | ---: |
| Bright | 256 | 1.3% | 3.4% | −0.5% |
| Basic | 256 | 2.2% | 1.7% | 0.7% |
| Liberty | 256 | −1.0% | −0.5% | −2.0% |
| Bright | 512 | 0.5% | 1.5% | 0.1% |
| Basic | 512 | 5.0% | 3.7% | −0.7% |
| Liberty | 512 | −0.8% | 2.5% | 3.9% |

At z17 with 256 px tiles, C saved −0.7% on Bright, 1.1% on Basic and −0.5% on Liberty. B adds rounding and range handling for modest gains.

## Repeat of A

Repeat A in reverse style and tile size order, adding z17 at 256 px. Times are median worker CPU milliseconds per 16-tile grid. Memory is maximum WASM linear memory in MiB.

| Style | XYZ z | CSS px | Before / A | Paired savings | Faster / 15 | Peak MiB before / A |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Bright | 18 | 256 | 66.85 / 65.88 | 1.3% | 9 | 7.75 / 7.75 |
| Basic | 18 | 256 | 32.64 / 32.16 | 2.8% | 13 | 6 / 6 |
| Liberty | 18 | 256 | 16.69 / 16.71 | −0.7% | 7 | 5.5 / 5.5 |
| Bright | 18 | 512 | 83.91 / 81.95 | 2.2% | 11 | 15.9375 / 15.9375 |
| Basic | 18 | 512 | 40.99 / 40.90 | 1.2% | 10 | 14.625 / 14.625 |
| Liberty | 18 | 512 | 26.22 / 25.97 | 1.3% | 10 | 14.125 / 10.125 |
| Bright | 17 | 256 | 121.40 / 119.76 | 0.7% | 11 | 12.625 / 12.625 |
| Basic | 17 | 256 | 38.93 / 38.55 | 1.2% | 10 | 6.1875 / 7.25 |
| Liberty | 17 | 256 | 17.08 / 17.05 | 1.9% | 11 | 5.5 / 5.5 |

All 225 A pairs had identical RGBA bytes. Basic z18 at 256 px showed the most consistent gain (26 faster pairs out of 30). Liberty at that size and zoom was slightly slower in both runs. Treat the smaller differences as inconclusive. These measurements do not include network or display time.
