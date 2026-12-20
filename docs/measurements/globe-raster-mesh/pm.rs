#[path = "crates/cli/src/pixelmatch.rs"]
mod pixelmatch;
fn main() {
    let mut files = std::env::args().skip(1).map(|name| std::fs::read(name).unwrap());
    let a = files.next().unwrap();
    let b = files.next().unwrap();
    assert_eq!(a.len(), 512 * 512 * 4);
    assert_eq!(a.len(), b.len());
    let mut out = vec![0; a.len()];
    println!("{}", pixelmatch::pixelmatch(&a, &b, &mut out, 512, 512, 0.1285));
    std::fs::write("pm.raw", out).unwrap();
}
