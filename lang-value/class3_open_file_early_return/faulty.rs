// Append one record to a segment file and sync it. The `?` operator returns early on error;
// the File is then dropped, which closes the descriptor.
use std::fs::OpenOptions;
use std::io::{self, Write};

fn append_record(path: &str, rec: &[u8]) -> io::Result<usize> {
    let mut f = OpenOptions::new().create(true).append(true).open(path)?;
    f.write_all(rec)?;
    f.sync_data()?;
    Ok(rec.len())
}

fn main() -> io::Result<()> {
    let n = append_record("segment.log", b"record-1\n")?;
    println!("appended {} bytes", n);
    Ok(())
}
