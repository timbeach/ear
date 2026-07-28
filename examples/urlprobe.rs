// Diagnostic probe: what does URL ingest actually produce?
// cargo run --example urlprobe -- <url>
fn main() -> anyhow::Result<()> {
    let url = std::env::args().nth(1).expect("usage: urlprobe <url>");
    let ing = ear::ingest::ingest(&ear::ingest::classify(&url))?;
    println!("title: {}", ing.title);
    println!("paragraphs: {}", ing.paragraphs.len());
    for (i, p) in ing.paragraphs.iter().enumerate().take(5) {
        let head: String = p.chars().take(90).collect();
        println!("  [{i}] ({} chars) {head}…", p.chars().count());
    }
    Ok(())
}
