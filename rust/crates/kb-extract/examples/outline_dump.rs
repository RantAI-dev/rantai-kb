//! Print the heading outline of a document from its page texts.
//!
//! `cargo run -p kb-extract --example outline_dump -- pages.json`, where the
//! file is a JSON array of page strings, zero-based.
#![allow(clippy::print_stdout, clippy::unwrap_used, clippy::expect_used)]

fn main() {
    let path = std::env::args()
        .nth(1)
        .expect("usage: outline_dump <pages.json>");
    let pages: Vec<String> =
        serde_json::from_str(&std::fs::read_to_string(path).expect("read")).expect("json");
    let (method, nodes) = kb_extract::outline::text_outline(&pages);
    let method = method.as_str();
    println!("method {method}");
    let level1 = nodes.iter().filter(|n| n.level == 1).count();
    println!(
        "nodes {} level1 {} level2+ {}",
        nodes.len(),
        level1,
        nodes.len() - level1
    );
    for node in &nodes {
        println!(
            "{}{} (p{})",
            "  ".repeat(node.level as usize - 1),
            node.title,
            node.start_page
        );
    }
}
