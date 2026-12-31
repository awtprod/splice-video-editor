//! Another program on the system clipboard, to try Splice's with (src/system_clipboard.rs):
//!
//! ```text
//! clipboard_peer copy TEXT   copy text and hold it until killed; `kill -STOP` makes it a
//!                            program that hangs, `kill` one that has gone
//! clipboard_peer picture     the same with a picture, as a screenshot tool does
//! clipboard_peer paste       print the text on the clipboard
//! ```

fn main() -> Result<(), arboard::Error> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut clipboard = arboard::Clipboard::new()?;
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["copy", text] => clipboard.set_text(text)?,
        ["picture"] => {
            let bytes = [200, 40, 40, 255].repeat(64 * 64).into();
            clipboard.set_image(arboard::ImageData { width: 64, height: 64, bytes })?;
        }
        ["paste"] => {
            println!("{}", clipboard.get_text()?);
            return Ok(());
        }
        _ => {
            eprintln!("usage: clipboard_peer copy TEXT | picture | paste");
            std::process::exit(2);
        }
    }
    println!("holding the clipboard");
    loop {
        std::thread::park();
    }
}
