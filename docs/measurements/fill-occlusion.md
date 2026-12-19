# Skipping redundant fill work

Compare 27a7fbb and the candidate on macOS arm64, Rust 1.100 and Node
26.13.0. In each checkout build the SIMD module with
`cargo build --locked -p ml2drender-wasm --no-default-features --target wasm32-unknown-unknown --profile wasm`.
From the candidate checkout with the render fixtures and package dependencies installed, run

```sh
node scripts/bench.ts base=../base candidate=. --paired --thread-cpu --filter 'bright z14–17' --samples 9
node scripts/bench.ts base=../base candidate=. --paired --thread-cpu --filter 'bright z18' --tiles 340 --pixels --samples 5
```

| Bright series | Median paired CPU time change | Faster pairs | RGBA |
| --- | ---: | ---: | --- |
| z14–17, 340 tiles | −1.6% | 9/9 | Identical |
| z18, first 340 tiles | −2.1% | 5/5 | Zero changed pixels |

These series measure throughput across tiles. Single-view results were
noisier. For example, z16.5 at a bearing of 17 degrees changed by +3.2%
over 31 pairs and −4.5% over 61 pairs. Neither run met the benchmark's
80% consistency threshold. The z18 time to first tile including initialization
was 4.7 ms before and 5.2 ms after in the five-pair run.

## Native cross-check

Use a release driver with the same Bright style and grid as
`scripts/bench.ts` (`streets("bright-v9.json")`, `pyramid(17)`). Start
one renderer per process, call `set_view(View::tile(z,x,y,512))` for each
tile, supply outstanding local resources from the fixtures, and hash
all 340 rendered buffers in order. Measure process user CPU time including
setup and hashing. Run the base, the lib.rs change alone, and both changes
in all six orders twice after one warmup triplet. Compare ratios within
each triplet. The digests matched throughout.

After builds finished, the combined change took 2.8% less time than base
(12/12 faster) and 1.7% less than the lib.rs change alone (12/12).
The lib.rs change alone measured −0.8% against base (8/12), too close
to call independently.
