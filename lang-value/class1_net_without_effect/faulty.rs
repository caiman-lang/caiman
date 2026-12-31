// Request handler with no effect annotation: it reports each request to the metrics endpoint.
// Rust has no effect system, so nothing in the signature says the function opens a socket.
use std::io::Write;
use std::net::TcpStream;

fn handle(req: &str) -> String {
    // Best-effort metrics report; errors are ignored, as a metrics path usually does.
    if let Ok(mut s) = TcpStream::connect("127.0.0.1:9") {
        let _ = s.write_all(b"requests_total 1\n");
    }
    req.to_string()
}

fn main() {
    println!("{}", handle("GET /events"));
}
