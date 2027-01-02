//! Prototype: hillshade and color relief for a GPU.
use super::*;
use crate::render::gpu::picture::{Picture, Pixels};

impl Dem {
    /// The side, twice, and the encoded elevations.
    pub(crate) fn rows(&self) -> (usize, usize, &[[u8; 4]]) {
        (self.stride, self.stride, &self.data)
    }
}

/// The two triangles of a tile.
pub(super) fn picture(
    ctx: &Ctx,
    tile: &RenderTile,
    pixels: Pixels,
    filter: Filter,
    place: [f32; 2],
    owner: Option<RenderTile>,
) -> Picture {
    if let Some(globe) = ctx.globe {
        let shift = globe.raster_shift(ctx);
        return Picture {
            under: None,
            pixels,
            nearest: filter == Filter::Nearest,
            vertices: Vec::new(),
            place,
            owner,
            globe: Some(globe.numbers(tile, shift)),
            flat: Some(crate::render::gpu::placement(ctx, tile, shift)),
        };
    }
    let (points, uv) = quad_geometry(ctx, tile);
    let vertex = |i: usize| [points[i][0] as f32, points[i][1] as f32, uv[i][0], uv[i][1], 1.];
    Picture {
        under: None,
        pixels,
        nearest: filter == Filter::Nearest,
        vertices: [1, 0, 2, 1, 2, 3].map(vertex).into(),
        place,
        owner,
        globe: None,
        flat: None,
    }
}

impl DemStyle<'_> {
    /// Assemble only loaded tiles. They all use the same source encoding.
    pub(crate) fn prepare(
        &self,
        ctx: &Ctx,
        resolved: &[(RenderTile, TileId)],
        dems: &[Option<Rc<DemTile>>],
        zoom: Option<u8>,
        owner: impl Fn(&RenderTile) -> Option<RenderTile>,
    ) -> Option<(Vec<Picture>, Vec<f32>)> {
        let mut tiles = resolved.iter().zip(dems).filter_map(|((t, _), d)| Some((t, d.as_ref()?))).peekable();
        let (_, first) = *tiles.peek()?;
        Some(match self {
            Self::Hillshade(params) => {
                let pictures = tiles.map(|(t, dem)| params.picture(ctx, t, dem, owner(t))).collect();
                (pictures, params.numbers(zoom))
            }
            Self::ColorRelief(layer) => {
                let ramp = ColorRamp::new(layer, ctx, first.elevations());
                let pictures = tiles.map(|(t, dem)| ramp.picture(ctx, t, dem, owner(t))).collect();
                (pictures, ramp.numbers(first.elevations()))
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dem_layers_share_loaded_tiles_but_use_distinct_textures() {
        let style = serde_json::json!({
            "version": 8,
            "sources": {"d": {"type": "raster-dem", "tiles": ["{z}/{x}/{y}"], "encoding": "terrarium"}},
            "layers": [
                {"id":"shade","type":"hillshade","source":"d"},
                {"id":"relief","type":"color-relief","source":"d","paint":{
                    "color-relief-opacity":0.5,
                    "color-relief-color":["interpolate",["linear"],["elevation"],0,"blue",300,"red"]
                }}
            ]
        });
        let r = crate::Renderer::new(&style.to_string(), crate::View::tile(0, 0, 0, 256)).unwrap();
        let ctx = r.ctx();
        let img = Image { w: 4, h: 4, data: [128, 0, 0, 255].repeat(16) };
        let heights = Dem::new(&img, "terrarium", [0.; 4]).unwrap();
        let dem = Rc::new(DemTile::new(Rc::new(SharedDem::new(heights)), vec![]));
        let tile = crate::render::dummy_tile();
        let missing = RenderTile { wrap: -1, ..tile };
        let resolved = [(missing, missing.canonical), (tile, tile.canonical)];
        let dems = [None, Some(Rc::clone(&dem))];
        let prepare = |layer: &Layer| {
            let paint = DemStyle::new(layer, &ctx, None).unwrap();
            let (mut pictures, numbers) = paint.prepare(&ctx, &resolved, &dems, Some(2), |tile| Some(*tile)).unwrap();
            assert_eq!(pictures.len(), 1);
            let picture = pictures.pop().unwrap();
            assert_eq!(picture.owner, Some(tile));
            (picture.pixels, numbers)
        };
        let (slopes, shade) = prepare(&r.style.layers[0]);
        assert_eq!(shade.last(), Some(&2.));
        let (elevations, ramp) = prepare(&r.style.layers[1]);
        assert!(matches!(&slopes, Pixels::Slopes(d, ..) if Rc::ptr_eq(d, &dem)));
        assert!(matches!(&elevations, Pixels::Heights(d) if Rc::ptr_eq(d, &dem)));
        assert!(!slopes.same(&elevations));
        assert_eq!(&ramp[..4], &dem.elevations().unpack);
        assert_eq!(&ramp[4..8], &[0.5, 2., 0., 300.]);
    }
}
