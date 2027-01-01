---
type: Issue
title: Map experience metrics
status: draft
---

# Map experience metrics

Frame benchmarks show what one draw costs. They do not show how long a person waits for a map, or whether labels jump while it loads. Web pages have shared measures for this in Web Vitals and Lighthouse, but those treat a map as a single canvas. The metrics below apply the same ideas to maps. The [first measurements](../measurements/map-experience.md) use them on a replayed session.

## Metrics

All times start when the host submits the view and end when a frame is presented. Lower is better for every metric.

| Metric | Definition | Closest web metric |
| --- | --- | --- |
| First Map Paint | Time to the first frame that shows tile content. A background color does not count. | First Contentful Paint |
| Map Speed Index | Time integral of the part of the picture that is still missing. | Speed Index |
| Map Complete | Time to the first frame with every tile and label, after all fades. | Largest Contentful Paint |
| Pan Response | 95th percentile of the time from a drag input to a frame at that position or a later one. | Interaction to Next Paint |
| Frame Overrun | Sum of the time each frame spends beyond 16.7 ms. | Total Blocking Time |
| Withdrawn Labels | Labels and icons that disappear while the camera is still, as a share of all that were shown. | Cumulative Layout Shift |

For the Map Speed Index, the missing part of a frame is its mean absolute RGB difference from the final frame, divided by the same difference for the frame without tiles, and limited to 1. It is 1 until the first frame. A map that shows most of its tiles early scores better than one that shows everything at the end, even when both complete at the same time.

Frame Overrun uses the frame budget rather than the 50 ms of Total Blocking Time, because a map animates while it loads. Report it separately for loading and dragging.

Withdrawn Labels counts a label by its layer, tile and feature. A label that returns later still counts as withdrawn. A label that moves to another anchor does not count, because queries do not report the anchor.

Report CPU time, requests, transferred bytes and frame count next to the metrics. They explain a result but do not describe what a person sees.

## Conditions

A result only has meaning with its style, place, zoom, size, pixel ratio, network, CPU speed, cache state and camera motion. Compare results only when all of them match. Use a place with many different characters, such as Tokyo, and one with a small alphabet, because glyphs dominate the first and tiles the second.

## Open questions

- Which values count as good? The [GL JS comparison](../measurements/gl-js-experience.md) and [zoom replay](../measurements/zoom-response.md) show earlier first tiles but slower zoom response on the phone profile. Check both on a real phone, including code downloads on first visits, before setting thresholds.
- How closely does the replay match a browser? It has no compositor, canvas upload or worker transfer. Map Speed Index and Map Complete [matched headless Chrome](../measurements/glyph-loading.md#comparison-with-the-node-replay) within 7% for Tokyo. A worker session and the drag metrics have not been compared.
- Should the metrics combine into one score? A score hides which part regressed, so report them separately for now.
- Should CI track them? Timings on shared runners vary. Request counts and bytes hardly do.
