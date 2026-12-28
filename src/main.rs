mod healthcheck;
mod listener;

use std::{env, process::exit, sync::Arc, thread};
use subtle::ConstantTimeEq;
use tiny_http::{Request, Response, Server};

/// The key clients must present. An empty one is refused, because a request
/// with an empty `API_KEY` header would match it.
fn usable_key(value: Option<String>) -> Result<String, &'static str> {
    match value {
        None => Err("API_KEY environment variable not set"),
        Some(key) if key.is_empty() => Err("API_KEY environment variable is empty"),
        Some(key) => Ok(key),
    }
}

fn request_is_authorised(request: &Request, expected: &str) -> bool {
    request
        .headers()
        .iter()
        .find(|h| h.field.equiv("API_KEY"))
        .is_some_and(|h| h.value.as_bytes().ct_eq(expected.as_bytes()).into())
}

fn log_request(request: &tiny_http::Request, status: u16, size: usize) {
    let date_time = jiff::ZonedDateTime::now().strftime("%d/%b/%Y:%H:%M:%S %z");
    let method = request.method();
    let uri = request.url();
    let protocol = request.http_version();
    let referer = request
        .headers()
        .iter()
        .find(|header| header.field.equiv("Referer"))
        .map(|header| header.value.to_string())
        .unwrap_or("-".to_string());
    let user_agent = request
        .headers()
        .iter()
        .find(|header| header.field.equiv("User-Agent"))
        .map(|header| header.value.to_string())
        .unwrap_or("-".to_string());
    let x_forwarded_for = request
        .headers()
        .iter()
        .find(|header| header.field.equiv("X-Forwarded-For"))
        .map(|header| header.value.to_string())
        .unwrap_or("-".to_string());
    println!(
        "{} [{}] \"{} {} {}\" {} {} \"{}\" \"{}\"",
        x_forwarded_for, date_time, method, uri, protocol, status, size, referer, user_agent
    );
}

fn main() {
    if env::args().nth(1).as_deref() == Some("--healthcheck") {
        healthcheck::run();
    }
    env_logger::init();
    let api_key: Arc<str> = match usable_key(env::var("API_KEY").ok()) {
        Ok(key) => key.into(),
        Err(e) => {
            log::error!("[Error] {e}");
            exit(1);
        }
    };
    let server = Server::http(healthcheck::BIND_ADDR).expect("[Error] Could not start server");
    let server = Arc::new(server);

    for _ in 0..4 {
        let server = server.clone();
        let api_key = api_key.clone();
        thread::spawn(move || {
            loop {
                handle(listener::next_request(&server), &api_key);
            }
        });
    }

    listener::watchdog();
}

fn handle(request: Request, api_key: &str) {
    if healthcheck::is_self_probe(&request) {
        healthcheck::respond(request);
        return;
    }

    let response = if !request_is_authorised(&request, api_key) {
        Response::from_data(vec![]).with_status_code(401)
    } else {
        let x_forwarded_for = request
            .headers()
            .iter()
            .find(|header| header.field.equiv("X-Forwarded-For"))
            .map(|header| header.value.to_string())
            .unwrap_or("".to_string());
        Response::from_string(x_forwarded_for)
    };
    log_request(
        &request,
        response.status_code().0,
        response.data_length().unwrap_or(0),
    );
    listener::respond(request, response);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        net::TcpStream,
    };

    #[test]
    fn a_missing_or_empty_key_is_refused() {
        assert!(usable_key(None).is_err());
        assert!(usable_key(Some(String::new())).is_err());
        assert_eq!(usable_key(Some("k".to_string())).as_deref(), Ok("k"));
    }

    fn reply_to(headers: &str) -> String {
        let server = Server::http("127.0.0.1:0").unwrap();
        let addr = server.server_addr().to_ip().unwrap();
        let worker = thread::spawn(move || handle(server.recv().unwrap(), "secret"));
        let mut stream = TcpStream::connect(addr).unwrap();
        write!(
            stream,
            "GET /ip HTTP/1.1\r\nHost: x\r\nConnection: close\r\n{headers}\r\n"
        )
        .unwrap();
        let mut reply = String::new();
        stream.read_to_string(&mut reply).unwrap();
        worker.join().unwrap();
        reply
    }

    #[test]
    fn only_the_right_key_gets_the_address() {
        let forwarded = "X-Forwarded-For: 192.0.2.7\r\n";
        let ok = reply_to(&format!("API_KEY: secret\r\n{forwarded}"));
        assert!(ok.starts_with("HTTP/1.1 200"), "{ok}");
        assert!(ok.ends_with("\r\n\r\n192.0.2.7"), "{ok}");
        for key in ["", "API_KEY: \r\n", "API_KEY: secre\r\n"] {
            let refused = reply_to(&format!("{key}{forwarded}"));
            assert!(refused.starts_with("HTTP/1.1 401"), "{refused}");
            assert!(!refused.contains("192.0.2.7"), "{refused}");
        }
    }
}
