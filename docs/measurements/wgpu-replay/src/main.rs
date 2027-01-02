use ml2d_render::{Renderer, View};
use serde_json::{Value, json};
use std::collections::HashMap;
use wgpu::{self as gpu, util::DeviceExt};

fn main() {
    let mut style = json!({
        "version":8, "sources":{"area":{"type":"geojson","data":{
            "type":"Polygon","coordinates":[[[-60,-40],[60,-40],[60,40],[-60,40],[-60,-40]]]
        }}}, "layers":[
            {"id":"area","type":"fill","source":"area","paint":{"fill-color":"red","fill-antialias":false}},
            {"id":"edge","type":"line","source":"area","paint":{"line-color":"blue","line-width":6}}
        ]
    });
    let view = View::tile(0, 0, 0, SIZE);
    let mut r = Renderer::new(&style.to_string(), view).unwrap();
    let adapter = pollster::block_on(gpu::Instance::default().request_adapter(&Default::default())).unwrap();
    let (device, queue) = pollster::block_on(adapter.request_device(&Default::default())).unwrap();
    let shaders = load_shaders();
    let mut meshes = HashMap::new();
    println!("{} on {:?}", adapter.get_info().name, adapter.get_info().backend);
    // The first paint edit is deliberately never presented. The next frame
    // depends on the writes from it as well as the initial geometry.
    for (step, edit) in [
        None,
        Some((0, "fill-color", json!("#00cc00"))),
        Some((1, "line-width", json!(10))),
        Some((0, "fill-opacity", json!(0.5))),
        Some((0, "fill-opacity", json!(1))),
        None,
    ]
    .into_iter()
    .enumerate()
    {
        if let Some((layer, property, value)) = edit {
            let id = &style["layers"][layer]["id"];
            let edits = json!([{"type":"paint","id":id,"property":property,"value":value}]);
            r.apply_layer_edits_json(&edits.to_string()).unwrap();
            style["layers"][layer]["paint"][property] = value;
        }
        assert!(r.needs().is_empty());
        let frame = r.gpu_frame().unwrap().to_bytes();
        let end = 4 + u32::from_le_bytes(frame[..4].try_into().unwrap()) as usize;
        let h: Value = serde_json::from_slice(&frame[4..end]).unwrap();
        assert_eq!(h["skipped"], json!([]));
        let payload = &frame[end..];
        if step > 0 {
            assert_eq!(h["creates"], json!([]), "paint change rebuilt geometry");
            assert!(h["writes"].as_array().unwrap().iter().all(|w| w["buffer"].as_str().unwrap().starts_with("shade")));
        }
        if step == 5 {
            assert!(payload.is_empty());
        }
        println!("Frame {step}, {} bytes uploaded, {} resizes", payload.len(), h["resizes"].as_array().unwrap().len());
        apply(&device, &queue, &mut meshes, &h, payload);
        if step == 1 {
            continue;
        }
        let image = replay(&device, &queue, &shaders, &h, &meshes);
        let mut fresh = Renderer::new(&style.to_string(), view).unwrap();
        assert!(fresh.needs().is_empty());
        compare(&image, fresh.render().unwrap());
    }
}

fn compare(image: &[u8], mut cpu: Vec<u8>) {
    // Rust returns straight alpha. The WebGPU target contains premultiplied RGBA.
    for pixel in cpu.chunks_exact_mut(4) {
        let alpha = u16::from(pixel[3]);
        for c in &mut pixel[..3] {
            *c = ((u16::from(*c) * alpha + 127) / 255) as u8;
        }
    }
    assert_eq!(image.len(), cpu.len());
    assert!(image.chunks_exact(4).filter(|p| *p == [0, 0, 255, 255]).count() > 1000);
    assert!(image.chunks_exact(4).filter(|p| p[0] > 0 || p[1] > 0).count() > 10000);
    let changed = image.chunks_exact(4).zip(cpu.chunks_exact(4)).filter(|(a, b)| a != b).count();
    println!("{changed} different pixels out of {}", SIZE * SIZE);
    let delta = image.iter().zip(&cpu).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
    println!("Max channel delta {delta}");
    assert!(delta <= 1);
}

const SIZE: u32 = 512;
const FORMAT: gpu::TextureFormat = gpu::TextureFormat::Rgba8Unorm;

struct Mesh {
    buffers: HashMap<String, gpu::Buffer>,
    packed: bool,
    index16: bool,
}

fn number(v: &Value) -> u64 {
    v.as_u64().unwrap()
}

// Apply writes in frame order, even when presentation is skipped. The fixture
// has one class per shade and no scattered geometry updates or image sheets.
fn apply(device: &gpu::Device, queue: &gpu::Queue, meshes: &mut HashMap<u64, Mesh>, h: &Value, payload: &[u8]) {
    use gpu::BufferUsages as Usage;
    let allocate = |bytes: &Value, usage| {
        device.create_buffer(&gpu::BufferDescriptor {
            label: None,
            size: number(bytes).max(4).next_multiple_of(4),
            usage: usage | Usage::COPY_DST,
            mapped_at_creation: false,
        })
    };
    for id in h["drops"].as_array().unwrap() {
        meshes.remove(&number(id)).unwrap();
    }
    for create in h["creates"].as_array().unwrap() {
        let mut buffers = HashMap::new();
        buffers.insert("vertex".into(), allocate(&create["vertex"], Usage::VERTEX));
        buffers.insert("index".into(), allocate(&create["index"], Usage::INDEX));
        for (i, bytes) in create["shades"].as_array().unwrap().iter().enumerate() {
            assert_eq!(create["modes"][i], 1);
            buffers.insert(format!("shade{i}"), allocate(bytes, Usage::STORAGE));
        }
        let mesh = Mesh { buffers, packed: create["packed"][0].as_bool().unwrap(), index16: create["index16"] == true };
        assert!(meshes.insert(number(&create["mesh"]), mesh).is_none());
    }
    for resize in h["resizes"].as_array().unwrap() {
        let mesh = meshes.get_mut(&number(&resize["mesh"])).unwrap();
        let channel = number(&resize["channel"]);
        assert!(resize["classMode"].is_null());
        if channel == 0 {
            mesh.packed = resize["packed"].as_bool().unwrap();
        }
        let buffer = mesh.buffers.get_mut(&format!("shade{channel}")).unwrap();
        *buffer = allocate(&resize["size"], Usage::STORAGE);
    }
    for w in h["writes"].as_array().unwrap() {
        assert!(w["scatterEnd"].is_null());
        let buffer = &meshes[&number(&w["mesh"])].buffers[w["buffer"].as_str().unwrap()];
        let at = number(&w["start"]) as usize;
        queue.write_buffer(buffer, number(&w["offset"]), &payload[at..at + number(&w["length"]) as usize]);
    }
}

fn draw(device: &gpu::Device, pass: &mut gpu::RenderPass, mesh: &Mesh, d: &Value, shader: &str) {
    let line = d["kind"] == "line";
    assert!(line || d["kind"] == "fill");
    assert_eq!(d["clip"], json!([0, 0, SIZE, SIZE]));
    assert_eq!(d["turn"], json!([1.0, 0.0]));
    assert!(d["owner"].is_null() && d["globe"].is_null());
    let module = device.create_shader_module(gpu::ShaderModuleDescriptor {
        label: d["kind"].as_str(),
        source: gpu::ShaderSource::Wgsl(shader.into()),
    });
    let fill_attrs = gpu::vertex_attr_array![0=>Float32x2,1=>Uint32];
    let line_attrs = gpu::vertex_attr_array![0=>Float32x2,1=>Sint8x4,2=>Uint32];
    let pipeline = device.create_render_pipeline(&gpu::RenderPipelineDescriptor {
        label: None,
        layout: None,
        vertex: gpu::VertexState {
            module: &module,
            entry_point: Some("vertex"),
            compilation_options: Default::default(),
            buffers: &[Some(gpu::VertexBufferLayout {
                array_stride: if line { 16 } else { 12 },
                step_mode: gpu::VertexStepMode::Vertex,
                attributes: if line { &line_attrs } else { &fill_attrs },
            })],
        },
        fragment: Some(gpu::FragmentState {
            module: &module,
            entry_point: Some("fragment"),
            compilation_options: Default::default(),
            targets: &[Some(gpu::ColorTargetState {
                format: FORMAT,
                blend: Some(gpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                write_mask: gpu::ColorWrites::ALL,
            })],
        }),
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });
    let mut view = [0f32; 64];
    let [sx, sy, tx, ty]: [f32; 4] = serde_json::from_value(d["toScreen"].clone()).unwrap();
    let unit = 2. / SIZE as f32;
    view[..8].copy_from_slice(&[
        unit * sx,
        -unit * sy,
        unit * tx - 1.,
        1. - unit * ty,
        unit,
        -unit,
        SIZE as f32,
        SIZE as f32,
    ]);
    view[12] = 1.;
    view[14] = 1.;
    // One shade per channel and the current format, as in Executor.#modes.
    view[25] = f32::from_bits(1 | 1 << 2 | 1 << 4 | u32::from(mesh.packed) << 6);
    view[26] = 1.; // No downsampling of the ground image.
    let uniform = device.create_buffer_init(&gpu::util::BufferInitDescriptor {
        label: None,
        contents: &view.into_iter().flat_map(f32::to_le_bytes).collect::<Vec<_>>(),
        usage: gpu::BufferUsages::UNIFORM,
    });
    let owners = texture(device, 1, gpu::TextureFormat::R32Uint, gpu::TextureUsages::TEXTURE_BINDING)
        .create_view(&Default::default());
    let camera = device.create_bind_group(&gpu::BindGroupDescriptor {
        label: None,
        layout: &pipeline.get_bind_group_layout(0),
        entries: &[
            gpu::BindGroupEntry { binding: 0, resource: uniform.as_entire_binding() },
            gpu::BindGroupEntry { binding: 1, resource: gpu::BindingResource::TextureView(&owners) },
        ],
    });
    let storage = gpu::BufferUsages::STORAGE;
    let unused = device.create_buffer(&gpu::BufferDescriptor {
        label: None,
        usage: storage,
        size: 4,
        mapped_at_creation: false,
    });
    let mut buffers = vec![&unused, &mesh.buffers["shade0"]];
    if line {
        buffers.extend([&unused, &mesh.buffers["shade1"]]);
    }
    let entries = buffers
        .iter()
        .enumerate()
        .map(|(i, b)| gpu::BindGroupEntry { binding: i as u32, resource: b.as_entire_binding() })
        .collect::<Vec<_>>();
    let shades = device.create_bind_group(&gpu::BindGroupDescriptor {
        label: None,
        layout: &pipeline.get_bind_group_layout(1),
        entries: &entries,
    });
    pass.set_pipeline(&pipeline);
    pass.set_bind_group(0, &camera, &[]);
    pass.set_bind_group(1, &shades, &[]);
    pass.set_vertex_buffer(0, mesh.buffers["vertex"].slice(..));
    pass.set_index_buffer(
        mesh.buffers["index"].slice(..),
        if mesh.index16 { gpu::IndexFormat::Uint16 } else { gpu::IndexFormat::Uint32 },
    );
    for piece in d["pieces"].as_array().unwrap() {
        let start = number(&piece[0]) as u32;
        pass.draw_indexed(start..start + number(&piece[1]) as u32, 0, 0..1);
    }
}

fn texture(device: &gpu::Device, side: u32, format: gpu::TextureFormat, usage: gpu::TextureUsages) -> gpu::Texture {
    device.create_texture(&gpu::TextureDescriptor {
        label: None,
        size: gpu::Extent3d { width: side, height: side, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: gpu::TextureDimension::D2,
        format,
        usage,
        view_formats: &[],
        texture_binding_view_dimension: None,
    })
}

fn load_shaders() -> Value {
    let shaders = std::process::Command::new("node")
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args([
            "--input-type=module",
            "-e",
            concat!(
                "import {FILL,LINE} from '../../../packages/ml2drender/src/webgpu/map-shaders.ts';",
                "console.log(JSON.stringify({fill:FILL,line:LINE}))"
            ),
        ])
        .output()
        .unwrap();
    assert!(shaders.status.success(), "{}", String::from_utf8_lossy(&shaders.stderr));
    serde_json::from_slice(&shaders.stdout).unwrap()
}

fn replay(
    device: &gpu::Device,
    queue: &gpu::Queue,
    shaders: &Value,
    h: &Value,
    meshes: &HashMap<u64, Mesh>,
) -> Vec<u8> {
    let target = texture(device, SIZE, FORMAT, gpu::TextureUsages::RENDER_ATTACHMENT | gpu::TextureUsages::COPY_SRC);
    let mut encoder = device.create_command_encoder(&Default::default());
    {
        let view = target.create_view(&Default::default());
        let mut pass = encoder.begin_render_pass(&gpu::RenderPassDescriptor {
            color_attachments: &[Some(gpu::RenderPassColorAttachment {
                view: &view,
                resolve_target: None,
                depth_slice: None,
                ops: gpu::Operations { load: gpu::LoadOp::Clear(gpu::Color::TRANSPARENT), store: gpu::StoreOp::Store },
            })],
            ..Default::default()
        });
        for d in h["draws"].as_array().unwrap() {
            draw(
                device,
                &mut pass,
                &meshes[&number(&d["mesh"])],
                d,
                shaders[d["kind"].as_str().unwrap()].as_str().unwrap(),
            );
        }
    }
    let buffer = device.create_buffer(&gpu::BufferDescriptor {
        label: None,
        size: (SIZE * SIZE * 4).into(),
        usage: gpu::BufferUsages::COPY_DST | gpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    encoder.copy_texture_to_buffer(
        target.as_image_copy(),
        gpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: gpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(SIZE * 4), rows_per_image: None },
        },
        target.size(),
    );
    queue.submit([encoder.finish()]);
    buffer.slice(..).map_async(gpu::MapMode::Read, |r| r.unwrap());
    device.poll(gpu::PollType::wait_indefinitely()).unwrap();
    buffer.slice(..).get_mapped_range().unwrap().to_vec()
}
