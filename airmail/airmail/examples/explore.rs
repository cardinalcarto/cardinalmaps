//! Print the vocabulary or a translated expression.
//! Run from airmail with `cargo run -p airmail --example explore -- 'tennis & lit'`.
use airmail::explore::{parse, vocabulary_text};

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let arg = args.next();
    anyhow::ensure!(
        args.next().is_none(),
        "quote the expression as one argument"
    );
    match arg.as_deref() {
        None => println!("{}", vocabulary_text(|_| true)),
        Some(input) => {
            let chip = parse(input)?;
            eprintln!("{chip}");
            println!("{}", serde_json::to_string_pretty(&chip.to_osm())?);
        }
    }
    Ok(())
}
