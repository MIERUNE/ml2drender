//! `ml2drender gltf`: an experimental GLB of the buildings of an area on a picture of the map.
//! Design: docs/issues/rendering-backends.md.
mod glb;
mod mesh;
mod metadata;

use glb::{Glb, VERTICES};
use mesh::{Ground, Mesh, Solid};
use ml2d_render::{ExportedBuilding, ExportedBuildings, Renderer, View, encode_png};
use ml2d_term::{ResourceLoader, load_style_source};
use serde_json::{Map, Value as J, json};
use std::collections::{HashMap, HashSet};
use std::f64::consts::{PI, TAU};
use std::path::{Path, PathBuf};

const USAGE: &str = "usage: ml2drender gltf <style.json|url> <out.glb> [--center <lng,lat>] [--zoom <z>] \
     [--size <width>x<height>] [--pixel-ratio <n>] [--assets <dir>]";

struct Options {
    style: String,
    out: PathBuf,
    center: Option<[f64; 2]>,
    zoom: Option<f64>,
    size: [u32; 2],
    pixel_ratio: f64,
    assets: PathBuf,
}

fn pair<T: std::str::FromStr>(value: &str, separator: char) -> Option<[T; 2]> {
    let (a, b) = value.split_once(separator)?;
    Some([a.trim().parse().ok()?, b.trim().parse().ok()?])
}

fn parse(root: &Path, args: &[String]) -> Option<Options> {
    let [style, out, rest @ ..] = args else { return None };
    let mut o = Options {
        style: style.clone(),
        out: out.into(),
        center: None,
        zoom: None,
        size: [1024, 1024],
        pixel_ratio: 2.,
        assets: root.join("fixtures/render/assets"),
    };
    for option in rest.chunks(2) {
        let [key, value] = option else { return None };
        match key.as_str() {
            "--center" => o.center = Some(pair(value, ',').filter(|c: &[f64; 2]| c.iter().all(|v| v.is_finite()))?),
            "--zoom" => o.zoom = Some(value.parse().ok().filter(|z: &f64| z.is_finite())?),
            "--size" => o.size = pair(value, 'x').filter(|s| !s.contains(&0))?,
            "--pixel-ratio" => o.pixel_ratio = value.parse().ok().filter(|r: &f64| r.is_finite() && *r > 0.)?,
            "--assets" => o.assets = value.into(),
            _ => return None,
        }
    }
    Some(o)
}

pub fn run(root: &Path, args: &[String]) {
    let Some(options) = parse(root, args) else {
        eprintln!("{USAGE}");
        std::process::exit(2);
    };
    match export(&options) {
        Ok(report) => print!("{report}"),
        Err(e) => {
            eprintln!("gltf: {e}");
            std::process::exit(1);
        }
    }
}

fn load(renderer: &mut Renderer, loader: &mut ResourceLoader) -> Result<(), String> {
    for _ in 0..32 {
        let needs = renderer.needs();
        if needs.is_empty() {
            return Ok(());
        }
        for resource in needs {
            let (bytes, error) = loader.fetch_blocking(&resource.url);
            if let Some(error) = error {
                return Err(error);
            }
            renderer.provide(&resource.url, bytes.as_deref());
        }
    }
    Err("the style keeps asking for resources".into())
}

/// Meters east and south of the center, on the plane that touches the WGS 84 ellipsoid there.
struct Frame {
    /// In Web Mercator, from 0 to 1.
    origin: [f64; 2],
    /// Meters for each unit of `origin`.
    scale: [f64; 2],
}

impl Frame {
    fn new([lng, lat]: [f64; 2]) -> Self {
        const A: f64 = 6378137.;
        const E2: f64 = 0.0066943799901413165;
        let phi = lat.to_radians();
        let w = (1. - E2 * phi.sin().powi(2)).sqrt();
        // The radii of curvature to the east and to the north.
        let (n, m) = (A / w, A * (1. - E2) / w.powi(3));
        Self {
            origin: [lng / 360. + 0.5, 0.5 - (PI / 4. + phi / 2.).tan().ln() / TAU],
            scale: [n, m].map(|r| TAU * phi.cos() * r),
        }
    }

    fn at(&self, p: [f64; 2]) -> Ground {
        [0, 1].map(|k| (p[k] - self.origin[k]) * self.scale[k])
    }
}

/// The middle of the bounds of a polygon, in Web Mercator.
fn middle(rings: &[Vec<[f64; 2]>]) -> [f64; 2] {
    [0, 1].map(|k| {
        let points = rings.iter().flatten();
        let (lo, hi) = points.fold((f64::MAX, f64::MIN), |(lo, hi), p| (lo.min(p[k]), hi.max(p[k])));
        (lo + hi) / 2.
    })
}

fn export(o: &Options) -> Result<String, String> {
    let error = |e| format!("{e:?}");
    let (json, dir) = load_style_source(&o.style, Some(&o.assets))?;
    let style: J = serde_json::from_str(&json).map_err(|e| format!("invalid style: {e}"))?;
    let center = o.center.unwrap_or_else(|| [0, 1].map(|i| style["center"][i].as_f64().unwrap_or(0.)));
    let view = View {
        center,
        zoom: o.zoom.unwrap_or_else(|| style["zoom"].as_f64().unwrap_or(0.)),
        width: o.size[0],
        height: o.size[1],
        pixel_ratio: o.pixel_ratio,
        tiled: false,
        ..View::tile(0, 0, 0, 512)
    };
    let mut loader = ResourceLoader::new(Some(o.assets.clone()), dir, None);

    // Labels need a viewpoint, and the buildings are meshes.
    let only = |keep: &dyn Fn(&str) -> bool| {
        let mut style = style.clone();
        if let Some(layers) = style["layers"].as_array_mut() {
            layers.retain(|l| l["type"].as_str().is_some_and(keep));
        }
        style.to_string()
    };
    let mut ground = Renderer::new(&only(&|t| t != "symbol" && t != "fill-extrusion"), view).map_err(error)?;
    load(&mut ground, &mut loader)?;
    let rgba = ground.render().map_err(error)?;
    drop(ground);
    let pixels = o.size.map(|s| (f64::from(s) * o.pixel_ratio).round() as u32);
    let png = encode_png(&rgba, pixels[0], pixels[1]).map_err(error)?;

    // The tiles around the area have the rest of the buildings on its edge.
    let mut renderer = Renderer::new(&only(&|t| t == "fill-extrusion"), View { margin: 64, ..view }).map_err(error)?;
    renderer.enable_feature_queries();
    load(&mut renderer, &mut loader)?;
    let exported = renderer.export_buildings().map_err(error)?;

    let frame = Frame::new(center);
    // Mercator units of half the area.
    let half = o.size.map(|s| f64::from(s) / (1024. * 2f64.powf(view.zoom)));
    let (bytes, report) = assemble(&exported, &frame, half, &png);
    std::fs::write(&o.out, &bytes).map_err(|e| format!("{}: {e}", o.out.display()))?;
    Ok(format!("{report}{} bytes, {} of them the picture of the ground\n", bytes.len(), png.len()))
}

/// The rows of a source layer.
#[derive(Default)]
struct Table<'a> {
    rows: Vec<metadata::Row<'a>>,
    /// By outline, since several style layers can draw a building.
    index: HashMap<(Vec<u64>, &'a Map<String, J>), u32>,
}

fn assemble(exported: &ExportedBuildings, frame: &Frame, half: [f64; 2], png: &[u8]) -> (Vec<u8>, String) {
    let mut glb = Glb::default();
    let mut tables: Vec<((&str, Option<&str>), Table)> = Vec::new();
    let mut meshes: Vec<(usize, usize, Mesh, bool)> = Vec::new();
    let mut earcut = earcut::Earcut::new();
    let (mut count, mut flat) = (0, 0);
    for (i, layer) in exported.layers.iter().enumerate() {
        let name = (layer.source.as_str(), layer.source_layer.as_deref());
        let t = tables.iter().position(|(n, _)| *n == name).unwrap_or_else(|| {
            tables.push((name, Table::default()));
            tables.len() - 1
        });
        let table = &mut tables[t].1;
        let mut mesh = Mesh::default();
        let mut translucent = false;
        for b in exported.buildings.iter().filter(|b| b.layer == i) {
            // A polygon belongs to the area that has its middle. It stays whole.
            let inside = |rings: &&Vec<Vec<[f64; 2]>>| {
                let middle = middle(rings);
                (0..2).all(|k| (-half[k]..half[k]).contains(&(middle[k] - frame.origin[k])))
            };
            let polygons: Vec<Vec<Vec<Ground>>> = b
                .polygons
                .iter()
                .filter(inside)
                .map(|rings| rings.iter().map(|ring| ring.iter().map(|&p| frame.at(p)).collect()).collect())
                .collect();
            if polygons.is_empty() {
                continue;
            }
            if b.height <= b.base {
                flat += 1;
                continue;
            }
            let outline = b.polygons.iter().flatten().flatten().flatten().map(|v| v.to_bits()).collect();
            let feature = *table.index.entry((outline, &b.properties)).or_insert_with(|| {
                table.rows.push((b.id.as_ref(), &b.properties));
                table.rows.len() as u32 - 1
            });
            translucent |= b.opacity < 1.;
            count += 1;
            let &ExportedBuilding { height, base, wall, roof, opacity, .. } = b;
            mesh.add(&Solid { feature, polygons: &polygons, height, base, wall, roof, opacity }, &mut earcut);
        }
        if !mesh.indices.is_empty() {
            meshes.push((i, t, mesh, translucent));
        }
    }

    let mut used = HashSet::new();
    let (mut classes, mut property_tables) = (Map::new(), Vec::new());
    let indices: Vec<Option<usize>> = tables
        .iter()
        .map(|((source, source_layer), table)| {
            let name = source_layer.unwrap_or(source);
            let class = metadata::identifier(name, &mut used);
            let (schema, table) = metadata::table(&mut glb, &class, name, &table.rows)?;
            classes.insert(class, schema);
            property_tables.push(table);
            Some(property_tables.len() - 1)
        })
        .collect();

    let (ground, mut materials) = ground(&mut glb, frame, half);
    let mut gltf_meshes = vec![ground];
    let mut nodes = vec![json!({"name": "ground", "mesh": 0})];
    let mut triangles = 0;
    for (layer, table, mesh, translucent) in &meshes {
        triangles += mesh.indices.len() / 3;
        let name = &exported.layers[*layer].id;
        let mut material = json!({"name": name, "pbrMetallicRoughness": {"metallicFactor": 0, "roughnessFactor": 1}});
        if *translucent {
            material["alphaMode"] = "BLEND".into();
        }
        materials.push(material);
        let primitive = mesh.write(&mut glb, materials.len() - 1, tables[*table].1.rows.len(), indices[*table]);
        nodes.push(json!({"name": name, "mesh": gltf_meshes.len()}));
        gltf_meshes.push(json!({"name": name, "primitives": [primitive]}));
    }
    let [lng, lat] =
        [(frame.origin[0] - 0.5) * 360., (2. * ((0.5 - frame.origin[1]) * TAU).exp().atan() - PI / 2.).to_degrees()];
    let image = glb.view(png, None);
    let mut root = json!({
        "asset": {
            "version": "2.0",
            "generator": "ml2drender",
            // glTF has no field for where a model is on the Earth.
            "extras": {"origin": {"crs": "OGC:CRS84", "coordinates": [lng, lat]}, "axes": "X east, Y up, Z south, in meters"},
        },
        "extensionsUsed": ["KHR_materials_unlit"],
        "scene": 0,
        "scenes": [{"nodes": (0..nodes.len()).collect::<Vec<_>>()}],
        "nodes": nodes,
        "meshes": gltf_meshes,
        "materials": materials,
        "textures": [{"source": 0, "sampler": 0}],
        "images": [{"bufferView": image, "mimeType": "image/png"}],
        "samplers": [{"magFilter": 9729, "minFilter": 9987, "wrapS": 33071, "wrapT": 33071}],
    });
    let extensions = root["extensionsUsed"].as_array_mut().unwrap();
    if !meshes.is_empty() {
        extensions.push("EXT_mesh_features".into());
    }
    if !property_tables.is_empty() {
        extensions.push("EXT_structural_metadata".into());
        root["extensions"] = json!({"EXT_structural_metadata": {
            "schema": {
                "id": "ml2drender",
                "classes": classes,
                "enums": {"optionalBoolean": {"valueType": "UINT8", "values": [
                    {"name": "false", "value": 0}, {"name": "true", "value": 1}, {"name": "missing", "value": 2},
                ]}},
            },
            "propertyTables": property_tables,
        }});
    }
    let mut report = format!("{count} buildings, {triangles} triangles\n");
    for (n, text) in [
        (exported.joined, "buildings in the covering tiles were joined from several tiles"),
        (exported.unidentified, "of these by equal properties, so touching buildings may have become one"),
        (exported.simplified, "buildings lost a roof shape, a pattern or rounded corners"),
        (flat, "buildings without a height were left out"),
    ] {
        if n > 0 {
            report += &format!("{n} {text}\n");
        }
    }
    (glb.finish(root), report)
}

/// The picture of the map as a mesh, and its material.
fn ground(glb: &mut Glb, frame: &Frame, half: [f64; 2]) -> (J, Vec<J>) {
    let [x, z] = [half[0] * frame.scale[0], half[1] * frame.scale[1]].map(|v| v as f32);
    let floats = |rows: &[f32]| rows.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>();
    let view = glb.view(&floats(&[-x, 0., -z, -x, 0., z, x, 0., z, x, 0., -z]), Some(VERTICES));
    let position = glb.accessor(json!({
        "bufferView": view, "componentType": 5126, "count": 4, "type": "VEC3", "min": [-x, 0, -z], "max": [x, 0, z],
    }));
    let view = glb.view(&floats(&[0., 1., 0.].repeat(4)), Some(VERTICES));
    let normal = glb.accessor(json!({"bufferView": view, "componentType": 5126, "count": 4, "type": "VEC3"}));
    let view = glb.view(&floats(&[0., 0., 0., 1., 1., 1., 1., 0.]), Some(VERTICES));
    let uv = glb.accessor(json!({"bufferView": view, "componentType": 5126, "count": 4, "type": "VEC2"}));
    let bytes: Vec<u8> = [0u16, 1, 2, 0, 2, 3].iter().flat_map(|v| v.to_le_bytes()).collect();
    let view = glb.view(&bytes, Some(glb::INDICES));
    let indices = glb.accessor(json!({"bufferView": view, "componentType": 5123, "count": 6, "type": "SCALAR"}));
    let mesh = json!({"name": "ground", "primitives": [{
        "attributes": {"POSITION": position, "NORMAL": normal, "TEXCOORD_0": uv}, "indices": indices, "material": 0,
    }]});
    let material = json!({
        "name": "ground",
        "pbrMetallicRoughness": {"baseColorTexture": {"index": 0}, "metallicFactor": 0, "roughnessFactor": 1},
        "extensions": {"KHR_materials_unlit": {}},
    });
    (mesh, vec![material])
}
