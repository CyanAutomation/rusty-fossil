//! Minimal disposable TCP/HTTP probe for the private transport network tests.
//! It contains no credentials and prints only an outcome class.
use std::env;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream, ToSocketAddrs};
use std::process::ExitCode;
use std::thread;
use std::time::{Duration, Instant};

fn main() -> ExitCode {
    let args: Vec<String> = env::args().collect();
    if args.len() != 4 || !matches!(args[3].as_str(), "http-ok" | "closed" | "serve") {
        eprintln!("probe requires host, port, and a supported outcome mode");
        return ExitCode::from(2);
    }
    let port = match args[2].parse::<u16>() {
        Ok(value) if value > 0 => value,
        _ => {
            eprintln!("probe port is invalid");
            return ExitCode::from(2);
        }
    };
    let address = match (args[1].as_str(), port).to_socket_addrs() {
        Ok(mut values) => match values.next() {
            Some(value) => value,
            None => {
                println!("unreachable");
                return ExitCode::from(10);
            }
        },
        Err(_) => {
            println!("unreachable");
            return ExitCode::from(10);
        }
    };
    if args[3] == "serve" {
        let listener = match TcpListener::bind(address) {
            Ok(value) => value,
            Err(_) => {
                println!("unavailable");
                return ExitCode::from(12);
            }
        };
        if listener.set_nonblocking(true).is_err() {
            eprintln!("sentinel listener mode could not be set");
            return ExitCode::from(12);
        }
        println!("sentinel-ready {}", address);
        let deadline = Instant::now() + Duration::from_secs(300);
        let mut accepted = 0u32;
        while Instant::now() < deadline && accepted < 128 {
            let mut stream = match listener.accept() {
                Ok((value, _)) => value,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(25));
                    continue;
                }
                Err(_) => break,
            };
            accepted += 1;
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut request = [0_u8; 1024];
            let _ = stream.read(&mut request);
            let _ = stream.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK",
            );
        }
        println!("sentinel-stopped accepted={accepted}");
        return ExitCode::SUCCESS;
    }
    let mut stream = match TcpStream::connect_timeout(&address, Duration::from_secs(2)) {
        Ok(value) => value,
        Err(_) => {
            println!("unreachable");
            return ExitCode::from(10);
        }
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    if args[3] == "http-ok" {
        if stream
            .write_all(b"GET /healthz HTTP/1.1\r\nHost: private-probe\r\nConnection: close\r\n\r\n")
            .is_err()
        {
            println!("unexpected-response");
            return ExitCode::from(11);
        }
        let mut response = [0_u8; 64];
        return match stream.read(&mut response) {
            Ok(count) if response[..count].starts_with(b"HTTP/1.1 200")
                || response[..count].starts_with(b"HTTP/1.0 200") =>
            {
                println!("http-ok");
                ExitCode::SUCCESS
            }
            _ => {
                println!("unexpected-response");
                ExitCode::from(11)
            }
        };
    }

    if stream.write_all(b"private-transport-peer-check\n").is_err() {
        println!("peer-closed");
        return ExitCode::SUCCESS;
    }
    let mut response = [0_u8; 1];
    match stream.read(&mut response) {
        Ok(0) | Err(_) => {
            println!("peer-closed");
            ExitCode::SUCCESS
        }
        Ok(_) => {
            println!("unexpected-response");
            ExitCode::from(11)
        }
    }
}
