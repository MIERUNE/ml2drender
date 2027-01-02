#![no_main]
//! Feeds arbitrary JSON to the style compiler. Replacing a style must match a new renderer.

use ml2d_render::{CompiledStyle, Renderer, View};

const SIZE: u32 = 32;

fn draw(renderer: &mut Renderer) -> Vec<u8> {
    // A glyph URL without {range} serves one range a round, so allow one round for each range.
    for _ in 0..1024 {
        let needs = renderer.needs();
        if needs.is_empty() {
            break;
        }
        for need in needs {
            renderer.provide(&need.url, None);
        }
    }
    renderer.render().expect("needs() settled")
}

#[unsafe(no_mangle)]
pub extern "C" fn LLVMFuzzerTestOneInput(data: *const u8, size: usize) -> i32 {
    let input = if size == 0 { &[][..] } else { unsafe { std::slice::from_raw_parts(data, size) } };
    let Ok(json) = std::str::from_utf8(input) else { return -1 };
    let _ = CompiledStyle::validate(json);
    let _ = CompiledStyle::validate_overlay(json);
    let view = View::tile(0, 0, 0, SIZE);
    let Ok(mut fresh) = Renderer::new(json, view) else { return -1 };
    let expected = draw(&mut fresh);
    let empty =
        r##"{"version":8,"sources":{},"layers":[{"id":"b","type":"background","paint":{"background-color":"#123"}}]}"##;
    let mut reused = Renderer::new(empty, view).unwrap();
    draw(&mut reused);
    reused.set_style(json).unwrap();
    assert!(draw(&mut reused) == expected, "a replaced style differs from a new renderer");
    0
}
