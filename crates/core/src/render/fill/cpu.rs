//! Draw a fill's interiors first, then its outlines across all tiles.
use super::*;

/// A tile and its outlines, retained until every interior has been drawn.
struct PreparedOutlines<'a, F> {
    tile: FillTile<'a, F>,
    outlines: Vec<(std::ops::Range<usize>, FillPaint<'a>)>,
    /// The screen positions of the rings, if the interiors left them.
    projected: Vec<[f64; 2]>,
}

/// Half-open antimeridian clip for a single outline edge (matching GL JS `clipAntimeridian()`).
pub(super) fn clip_outline_edge_z0(
    [lo, hi]: [f64; 2],
    [pa, pb]: [[f64; 2]; 2],
    [sa, sb]: [[f64; 2]; 2],
    [va, vb]: [[f32; 2]; 2],
    to_screen: &impl Fn([f64; 2]) -> [f64; 2],
) -> Option<([[f64; 2]; 2], [[f64; 2]; 2], [[f32; 2]; 2])> {
    if (pa[0] < lo && pb[0] < lo) || (pa[0] >= hi && pb[0] >= hi) {
        return None;
    }
    if !(pa[0] < lo || pa[0] >= hi || pb[0] < lo || pb[0] >= hi) {
        return Some(([pa, pb], [sa, sb], [va, vb]));
    }
    let dx = pb[0] - pa[0];
    if dx == 0.0 {
        return None;
    }
    let (t0, t1) = if dx > 0.0 {
        (((lo - pa[0]) / dx).max(0.0), ((hi - pa[0]) / dx).min(1.0))
    } else {
        (((hi - pa[0]) / dx).max(0.0), ((lo - pa[0]) / dx).min(1.0))
    };
    if t0 >= t1 {
        return None;
    }
    let lerp_p = |t: f64| [pa[0] + (pb[0] - pa[0]) * t, pa[1] + (pb[1] - pa[1]) * t];
    let lerp_v = |t: f32| [va[0] + (vb[0] - va[0]) * t, va[1] + (vb[1] - va[1]) * t];
    let (pa, pb) = (lerp_p(t0), lerp_p(t1));
    let (sa, sb) = (to_screen(pa), to_screen(pb));
    let (va, vb) = (lerp_v(t0 as f32), lerp_v(t1 as f32));
    Some(([pa, pb], [sa, sb], [va, vb]))
}

/// Outlines are drawn after all fills (MapLibre's separate outline pass).
#[expect(clippy::too_many_arguments)]
fn draw_fill_outlines<F: Fn([f64; 2]) -> [f64; 2]>(
    target: &mut Target,
    ctx: &Ctx,
    pass: Pass,
    outline_hidden: bool,
    #[cfg(feature = "scene-capture")] has_outline_color: bool,
    covered: &raster::BitSet,
    prepared: Vec<PreparedOutlines<'_, F>>,
    screen_buf: &mut Vec<[f64; 2]>,
    scratch: &mut FillScratch,
    #[cfg(feature = "scene-capture")] mut scene: Option<&mut crate::Scene>,
) {
    // Reading `occ` while drawing needs it out of the target, so its culling is applied here instead.
    let (w, layer_index) = (target.w, target.layer);
    let occ =
        if outline_hidden && pass == Pass::Translucent { std::mem::take(&mut target.occ) } else { Default::default() };
    let cull = target.cull;
    target.cull = cull && occ.is_empty();
    let below = |i: usize| occ[i] < layer_index || !cull && occ[i] != layer_index;
    let visible = |i: usize| match (outline_hidden, pass) {
        (true, Pass::All) => !covered.get(i),
        (true, _) => below(i),
        _ => true,
    };
    let scroll = ctx.transform.pan.map_or([0; 2], |pan| pan.offset);
    let plane = ctx.transform.warp().and_then(|warp| warp.plane());
    for PreparedOutlines { tile, outlines, projected } in prepared {
        let (mask, projection) = (tile.tf.mask, &tile.projection);
        let clip_rect = tile.rect.unwrap_or(tile.clip);
        let outline_mask = tile.rect.is_none().then_some(mask);
        let outline_rows = outline_mask.and_then(raster::Mask::rows_slice);
        let outline_inner = outline_mask.and_then(raster::Mask::inner_rect);
        let simple_clip = outline_mask.is_none() && scroll == [0; 2];
        let mut cache = projected.as_slice();
        let to_screen = |p: [f64; 2]| tile.to_screen(p);
        let clip_z0 = projection.clip_z0;
        for (range, paint) in outlines {
            let pattern_size = paint.pattern_size();
            // Capture explicit projected outlines from actual ring edges, never
            // from the interior triangles (which would expose diagonals).
            #[cfg(feature = "scene-capture")]
            let stroke = match paint {
                FillPaint::Color(c)
                    if scene.is_some() && has_outline_color && ctx.transform.is_projected() && c[3] > 0.0 =>
                {
                    Some(crate::scene::rgba8(c))
                }
                _ => None,
            };
            let solid_blender = match paint {
                FillPaint::Color(color) => Some(line_segment::Blender::new(color)),
                FillPaint::Pattern { .. } => None,
            };
            for i in range {
                let Some(shape) = tile.shape(i, clip_rect) else { continue };
                let (points, rings, edge) = (shape.ring_points(), shape.ring_lens, shape.edge);
                let is_smooth_poly = shape.smooth;
                let certified = shape.polygon.rings && tile.crs_warp.is_some();
                let screen = if !edge && !cache.is_empty() {
                    let (ring, rest) = cache.split_at(points.len());
                    cache = rest;
                    ring
                } else {
                    tile.project(&shape, points.len(), screen_buf);
                    screen_buf.as_slice()
                };
                if (!ctx.transform.is_projected() || is_smooth_poly || certified) && outside_clip(screen, clip_rect) {
                    continue;
                }
                update_vary(&mut scratch.vary, tile.pattern.as_ref(), pattern_size, points, screen);
                let pure_globe_outline = !edge && clip_z0.is_none() && projection.pure_globe_untranslated;
                let mut start = 0;
                for &len in rings {
                    // An open ring (a line) is closed back to its start (`_ringPathIndices`).
                    let open = len >= 2 && points[start] != points[start + len - 1];
                    // Solid Mercator, smooth projected, and on-map pure-globe outlines have no varyings, seams or bent edges.
                    if let Some(blender) = &solid_blender
                        && (!ctx.transform.is_projected() || is_smooth_poly || certified || pure_globe_outline)
                    {
                        let ring = &screen[start..start + len];
                        #[cfg(feature = "scene-capture")]
                        if let (Some(scene), Some(color)) = (scene.as_deref_mut(), stroke) {
                            scene.push_fill([0; 4], Some(color), ring, &[len], clip_rect);
                        }
                        // Rectangular tiles have no per-pixel mask. Pick the depth test
                        // outside the edge loop, keeping the general path for pans and masks.
                        if simple_clip && !outline_hidden && !target.cull {
                            raster::solid_ring(target, clip_rect, ring, open, [0; 2], blender, |_, _, _, _| true);
                        } else if simple_clip && !occ.is_empty() {
                            raster::solid_ring(target, clip_rect, ring, open, [0; 2], blender, |_, i, _, _| below(i));
                        } else if scroll == [0; 2]
                            && !target.cull
                            && let Some(rows) = outline_rows
                        {
                            let inside_inner = outline_inner.is_some_and(|[il, it, ir, ib]| {
                                let (l, t, r, b) = (il as f64 + 1.0, it as f64 + 1.0, ir as f64 - 1.0, ib as f64 - 1.0);
                                ring.iter().all(|p| p[0] >= l && p[0] <= r && p[1] >= t && p[1] <= b)
                            });
                            if !outline_hidden {
                                if inside_inner {
                                    raster::solid_ring(target, clip_rect, ring, open, [0; 2], blender, |_, _, _, _| {
                                        true
                                    });
                                } else {
                                    raster::solid_ring(target, clip_rect, ring, open, [0; 2], blender, |_, _, x, y| {
                                        let r = &rows[y];
                                        x >= r.start && x < r.end
                                    });
                                }
                            } else if pass == Pass::All {
                                if inside_inner {
                                    raster::solid_ring(target, clip_rect, ring, open, [0; 2], blender, |_, i, _, _| {
                                        !covered.get(i)
                                    });
                                } else {
                                    raster::solid_ring(target, clip_rect, ring, open, [0; 2], blender, |_, i, x, y| {
                                        !covered.get(i) && {
                                            let r = &rows[y];
                                            x >= r.start && x < r.end
                                        }
                                    });
                                }
                            } else {
                                raster::solid_ring(target, clip_rect, ring, open, [0; 2], blender, |t, i, x, y| {
                                    t.visible(i) && visible(i) && {
                                        let r = &rows[y];
                                        x >= r.start && x < r.end
                                    }
                                });
                            }
                        } else {
                            raster::solid_ring(target, clip_rect, ring, open, scroll, blender, |t, i, x, y| {
                                t.visible(i) && visible(i) && outline_mask.is_none_or(|m| m.get(x, y))
                            });
                        }
                        start += len;
                        continue;
                    }
                    #[cfg(feature = "scene-capture")]
                    let mut segments = Vec::new();
                    for i in 1..len + open as usize {
                        let (a, b) = (start + i - 1, start + i % len);
                        let (mut pa, mut pb) = (points[a], points[b]);
                        let (mut sa, mut sb) = (screen[a], screen[b]);
                        let (mut va, mut vb) = if pattern_size.is_some() {
                            (scratch.vary[a], scratch.vary[b])
                        } else {
                            ([0.; 2], [0.; 2])
                        };
                        if let Some(range_z0) = clip_z0 {
                            let Some(([cpa, cpb], [csa, csb], [cva, cvb])) =
                                clip_outline_edge_z0(range_z0, [pa, pb], [sa, sb], [va, vb], &to_screen)
                            else {
                                continue;
                            };
                            (pa, pb, sa, sb, va, vb) = (cpa, cpb, csa, csb, cva, cvb);
                        }
                        if !(sa[0].is_finite() && sa[1].is_finite() && sb[0].is_finite() && sb[1].is_finite()) {
                            continue;
                        }
                        // Where the tile cuts a polygon that goes on to the pole.
                        if edge
                            && pa[1] == pb[1]
                            && !(0.0 < pa[1] && pa[1] < EXTENT)
                            && ctx.transform.warp().is_some_and(|w| !w.is_globe())
                        {
                            continue;
                        }
                        if ctx.transform.is_projected() && bent(to_screen, pa, pb, sa, sb, BENT_MIN) {
                            continue;
                        }
                        #[cfg(feature = "scene-capture")]
                        if stroke.is_some() && sa.into_iter().chain(sb).all(f64::is_finite) {
                            segments.extend([sa, sb]);
                        }
                        let none = [[0.0; 2]; 2];
                        // A tilted flat map shows less ground per pixel at the nearer end, as in `FillPainter`.
                        let near = match (plane, pattern_size) {
                            (Some(plane), Some(_)) => Some([sa, sb].map(|p| plane.scale(p) as f32)),
                            _ => None,
                        };
                        let near = near.filter(|near| near.iter().all(|v| *v > 0.0));
                        raster::line(
                            target,
                            &|x, y| mask.get(x, y) && visible(y * w + x),
                            sa,
                            sb,
                            scroll,
                            &mut |dist, t| {
                                let alpha = 1.0 - raster::smoothstep(0.0, 1.0, dist as f32);
                                let t = t as f32;
                                let t = near.map_or(t, |[a, b]| t * b / (a + (b - a) * t));
                                let v = [va[0] + (vb[0] - va[0]) * t, va[1] + (vb[1] - va[1]) * t];
                                Some(paint.shade(v, &none).map(|c| c * alpha))
                            },
                        );
                    }
                    #[cfg(feature = "scene-capture")]
                    if let (Some(scene), Some(color)) = (scene.as_deref_mut(), stroke)
                        && !segments.is_empty()
                    {
                        // Two-point rings keep disjoint clipped segments separate.
                        scene.items.push(crate::SceneItem::Fill {
                            color: [0; 4],
                            outline: Some(color),
                            ring_lens: vec![2; segments.len() / 2],
                            points: segments,
                            clip: clip_rect,
                        });
                    }
                    start += len;
                }
            }
        }
    }
    if !occ.is_empty() {
        target.occ = occ;
    }
    target.cull = cull;
}

/// Returns whether anything was drawn in `Pass::Opaque`.
pub(crate) fn draw(
    target: &mut Target,
    layer: &Layer,
    ctx: &Ctx,
    tiles: &[TileFeatures],
    pass: Pass,
    mut index: Option<&mut crate::FeatureIndex>,
    #[cfg(feature = "scene-capture")] mut scene: Option<&mut crate::Scene>,
) -> bool {
    // Capture in style order, including the outline pass of an opaque fill.
    if let Some(index) = &mut index {
        index.begin_layer(layer, target.clip);
    }
    let Some(lp) = FillLayerPaint::new(layer, ctx, tiles.first().map(|t| t.tile), pass) else {
        return false;
    };
    let capturing = cfg_select! {
        feature = "scene-capture" => index.is_some() || scene.is_some(),
        _ => index.is_some(),
    };
    // The opaque pass already drew the interiors. Only outlines and
    // feature/scene capture can still need a bucket in the second pass.
    if pass == Pass::Translucent && !lp.antialias && !capturing {
        return false;
    }
    let hide_self = pass == Pass::Translucent && lp.outline_hidden;
    let is_projected = ctx.transform.is_projected();
    let plane = ctx.transform.warp().and_then(|warp| warp.plane());
    // The layer's opaque interior hides its own outline (the depth test). In `Pass::All`,
    // `covered` records the interior (tile masks are disjoint, so one buffer serves all tiles);
    // in `Pass::Translucent`, the opaque pass recorded it in `Target::occ` as this layer.
    let mut covered =
        raster::BitSet::zeroed(if lp.outline_hidden && pass == Pass::All { target.w * target.h } else { 0 });
    // Holding all edges until the outline pass took more memory than the buckets.
    let mut prepared = Vec::new();
    // Keep at most 1 MiB of Mercator positions across all tiles of this layer.
    let mut remaining = 65_536;
    let names = ctx.images.names();
    let lookup = |name: &str| names.contains(name);
    let env = ctx.eval_environment(ctx.transform.zoom).with_image_lookup(&lookup);
    let mut fill_scan = None;
    let mut clipped = Vec::new();
    let mut screen = Vec::new();
    let mut scratch = FillScratch::default();
    let partial = if !ctx.keep_buckets
        && !capturing
        && !ctx.queryable
        && !is_projected
        && lp.rounding.is_none()
        && lp.shared_paint
    {
        ctx.bucket_inputs.and_then(|groups| groups.get(&layer.bucket_id)).filter(|g| !g.per_feature())
    } else {
        None
    };
    for tf in tiles {
        let (clip, rect) = if capturing {
            (target.clip, tf.mask.rectangle_clip(target.clip))
        } else {
            let Some((clip, mask)) = tf.mask.draw_clip(target.clip) else { continue };
            if target.clip_hidden(clip, hide_self) {
                continue;
            }
            (clip, mask.is_none().then_some(clip))
        };
        let tr = ctx.translate(layer, "fill", &tf.tile);
        let pattern = lp.has_pattern.then(|| pattern::TilePattern::new(ctx, &tf.tile).on_ground(ctx, &tf.tile, tr));
        let build = |area: Option<[f32; 4]>| {
            // Partial meshes never enter the persistent tile cache.
            if let (Some(group), Some(a)) = (partial, area)
                && (a[2] - a[0]) * (a[3] - a[1]) < (EXTENT as f32).powi(2) * 0.75
            {
                if pass != Pass::All || !group.single_layer() {
                    return ctx.clipped_fill(layer, tf, a, !group.single_layer());
                }
                return Rc::new(FillBucket::build(layer, ctx, tf, 0., Some(a)));
            }
            fill_bucket_for_tile(layer, ctx, tf, lp.rounding)
        };
        let tile = fill_tile(ctx, tf, build, tr, clip, rect, pattern);
        let Some(&(first, _)) = tile.bucket.groups.first() else { continue };
        if let Some(index) = &mut index {
            index.begin_tile(tf.mask);
        }
        let mut caches = tile.bucket.caches(ctx, tr);
        let mut outlines = Vec::new();
        let mut projected = Vec::new();
        let mut reuse_until =
            if is_projected && lp.antialias && pass == Pass::All { tile.bucket.polygons.len() } else { 0 };
        if !lp.shared_paint && !lp.transitioning && fill_scan.is_none() {
            use ex::style::Paint;
            let keys: &[Paint] = if lp.has_outline_color {
                &[Paint::FillOpacity, Paint::FillColor, Paint::FillOutlineColor]
            } else {
                &[Paint::FillOpacity, Paint::FillColor]
            };
            let plan = layer.fill_plan.get_or_init(|| std::sync::Arc::new(layer.property_plan(keys.iter().copied())));
            fill_scan = Some(PaintScan::new(ctx, layer, plan, &env));
        }
        let shared = [(first, 0..tile.bucket.polygons.len())];
        let one_group = lp.shared_paint && !capturing;
        let groups = if !one_group {
            &tile.bucket.groups[..]
        } else if lp.antialias && pass == Pass::All {
            tile.clipped_groups(first, &mut clipped).unwrap_or(&shared)
        } else {
            &shared
        };
        for (i, polygons) in groups {
            if !one_group && tile.all_outside(polygons.clone()) {
                continue;
            }
            let f = &tile.bucket.features[*i];
            let Some(fill) = lp.feature(layer, ctx, &tf.tile, f, &mut fill_scan, pass) else { continue };
            if lp.antialias && fill.visible {
                if !is_projected && one_group && pass == Pass::All && groups.len() == 1 {
                    reuse_until = tile.reserve_outline(&mut projected, &mut remaining);
                }
                outlines.push((polygons.clone(), fill.outline_color.map_or(fill.paint, FillPaint::Color)));
            }
            if !fill.draws_interior && !capturing {
                continue;
            }
            let mut painter = FillPainter {
                target,
                covered: &mut covered,
                mask: tf.mask,
                clip: rect.unwrap_or(clip),
                rect,
                fill,
                opaque: match fill.paint {
                    FillPaint::Color(c) => raster::opaque_pixel(c),
                    FillPaint::Pattern { .. } => None,
                },
                constant_opaque: lp.constant_opaque,
                is_projected,
                plane,
                index: index.as_deref_mut(),
                #[cfg(feature = "scene-capture")]
                scene: scene.as_deref_mut(),
                #[cfg(feature = "scene-capture")]
                layer_index: layer.index,
            };
            for i in polygons.clone() {
                let projected = (i < reuse_until).then_some(&mut projected);
                draw_polygon(&mut painter, ctx, &tile, &mut caches, i, projected, &mut screen, &mut scratch);
            }
            if let Some(index) = &mut index {
                index.finish_feature(tf, f);
            }
        }
        drop(caches);
        if !outlines.is_empty() {
            prepared.push(PreparedOutlines { tile, outlines, projected });
        }
    }
    draw_fill_outlines(
        target,
        ctx,
        pass,
        lp.outline_hidden,
        #[cfg(feature = "scene-capture")]
        lp.has_outline_color,
        &covered,
        prepared,
        &mut screen,
        &mut scratch,
        #[cfg(feature = "scene-capture")]
        scene,
    );
    pass == Pass::Opaque
}
