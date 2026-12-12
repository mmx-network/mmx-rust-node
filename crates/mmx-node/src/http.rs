//! Bounded HTTP/1 transport. Socket tasks share a readiness-driven runtime.
//! Node requests run on a separate pool and retain their slot until the reply
//! has been sent, so slow readers cannot accumulate large responses.
use crate::{error, rpc, webapi, Node, Result};
use std::{
    io,
    sync::{Arc, Mutex},
    thread::{self, JoinHandle},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::{oneshot, Semaphore},
    task::JoinSet,
    time::{sleep, timeout, timeout_at, Instant},
};
use vnx::serde_json::json;

const MAX_BODY: usize = 1024 * 1024;
const MAX_HEADERS: usize = 16 * 1024;
const MAX_RPC_WORKERS: usize = 16;
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);
type HttpResult<T> = std::result::Result<T, (u16, &'static str)>;
type Input = BufReader<TcpStream>;

async fn line(input: &mut Input, out: &mut Vec<u8>, max: usize) -> HttpResult<usize> {
    let size = input
        .take((max + 1) as u64)
        .read_until(b'\n', out)
        .await
        .map_err(|_| (400, "HTTP read failed"))?;
    if size < 2 || size > max || !out.ends_with(b"\r\n") {
        return Err((400, "invalid or oversized HTTP line"));
    }
    Ok(size)
}

async fn headers(input: &mut Input) -> HttpResult<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let remaining = MAX_HEADERS - out.len();
        if line(input, &mut out, remaining).await? == 2 {
            return Ok(out);
        }
    }
}

async fn read_body(input: &mut Input, body: &mut Vec<u8>, size: usize) -> HttpResult<()> {
    let read = input
        .take(size as u64)
        .read_to_end(body)
        .await
        .map_err(|_| (400, "HTTP body read failed"))?;
    if read != size {
        return Err((400, "incomplete HTTP body"));
    }
    Ok(())
}

struct Request {
    method: String,
    target: String,
    body: Vec<u8>,
    http11: bool,
    keep_alive: bool,
}

async fn request(input: &mut Input) -> HttpResult<Request> {
    let raw = headers(input).await?;
    let mut fields = [httparse::EMPTY_HEADER; 64];
    let mut request = httparse::Request::new(&mut fields);
    if !request
        .parse(&raw)
        .map_err(|_| (400, "invalid HTTP headers"))?
        .is_complete()
    {
        return Err((400, "incomplete headers"));
    }
    let method = request.method.ok_or((400, "missing method"))?.to_owned();
    let target = request.path.ok_or((400, "missing target"))?.to_owned();
    let http11 = request.version == Some(1);
    if matches!(target.as_str(), "/rpc" | "/") && method != "POST" {
        return Err((405, "POST JSON-RPC requests to /rpc"));
    }

    let mut length = None;
    let mut chunked = false;
    let mut expect = false;
    let mut close = false;
    let mut keep_alive = http11;
    for field in request.headers.iter() {
        let value = std::str::from_utf8(field.value)
            .map_err(|_| (400, "invalid header value"))?
            .trim();
        if field.name.eq_ignore_ascii_case("content-length") {
            if length.is_some() || value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
                return Err((400, "invalid content length"));
            }
            let size = value
                .parse::<usize>()
                .map_err(|_| (413, "body too large"))?;
            if size > MAX_BODY {
                return Err((413, "body exceeds 1 MiB"));
            }
            length = Some(size);
        } else if field.name.eq_ignore_ascii_case("transfer-encoding") {
            if !http11 || chunked || !value.eq_ignore_ascii_case("chunked") {
                return Err((400, "unsupported transfer encoding"));
            }
            chunked = true;
        } else if field.name.eq_ignore_ascii_case("expect") {
            if !http11 || !value.eq_ignore_ascii_case("100-continue") {
                return Err((417, "unsupported expectation"));
            }
            expect = true;
        } else if field.name.eq_ignore_ascii_case("connection") {
            for token in value.split(',').map(str::trim) {
                close |= token.eq_ignore_ascii_case("close");
                keep_alive |= token.eq_ignore_ascii_case("keep-alive");
            }
        }
    }
    if chunked && length.is_some() {
        return Err((400, "ambiguous HTTP framing"));
    }
    if expect {
        input
            .get_mut()
            .write_all(b"HTTP/1.1 100 Continue\r\n\r\n")
            .await
            .map_err(|_| (400, "HTTP write failed"))?;
    }

    let mut body = Vec::new();
    if chunked {
        let mut raw = Vec::new();
        let mut chunks = 0;
        loop {
            raw.clear();
            line(input, &mut raw, 1024).await?;
            let size = raw[..raw.len() - 2]
                .split(|b| *b == b';')
                .next()
                .unwrap_or_default();
            if size.is_empty() || !size.iter().all(|b| b.is_ascii_hexdigit()) {
                return Err((400, "invalid chunk size"));
            }
            let size = usize::from_str_radix(
                std::str::from_utf8(size).map_err(|_| (400, "invalid chunk"))?,
                16,
            )
            .map_err(|_| (413, "chunk too large"))?;
            if size == 0 {
                let raw = headers(input).await?;
                let mut fields = [httparse::EMPTY_HEADER; 64];
                if !httparse::parse_headers(&raw, &mut fields)
                    .map_err(|_| (400, "invalid trailers"))?
                    .is_complete()
                {
                    return Err((400, "incomplete trailers"));
                }
                break;
            }
            chunks += 1;
            if chunks >= 4096 {
                return Err((400, "too many HTTP chunks"));
            }
            if size > MAX_BODY - body.len() {
                return Err((413, "body exceeds 1 MiB"));
            }
            read_body(input, &mut body, size).await?;
            let mut end = [0; 2];
            input
                .read_exact(&mut end)
                .await
                .map_err(|_| (400, "incomplete chunk delimiter"))?;
            if end != *b"\r\n" {
                return Err((400, "invalid chunk delimiter"));
            }
        }
    } else {
        read_body(input, &mut body, length.unwrap_or(0)).await?;
    }
    Ok(Request {
        method,
        target,
        body,
        http11,
        keep_alive: keep_alive && !close,
    })
}

struct Handler {
    node: Arc<Mutex<Node>>,
    cache: Option<rpc::cache::Shared>,
    slots: Arc<Semaphore>,
}
impl Handler {
    fn respond(&self, request: Request, end: std::time::Instant) -> webapi::Response {
        if matches!(request.target.as_str(), "/rpc" | "/") {
            let (status, body) = match rpc::json_response_until(&self.node, &request.body, end) {
                Some(body) => (200, body),
                None => (204, Vec::new()),
            };
            webapi::Response {
                status,
                body,
                content_type: "application/json",
            }
        } else {
            webapi::respond(
                &self.node,
                self.cache.as_ref(),
                &request.method,
                &request.target,
                &request.body,
                end,
            )
        }
    }
}

async fn serve(stream: TcpStream, handler: Arc<Handler>, budget: Duration) -> io::Result<()> {
    stream.set_nodelay(true)?;
    let mut input = BufReader::new(stream);
    while !timeout(budget, input.fill_buf()).await??.is_empty() {
        let end = Instant::now() + budget;
        let request = match timeout_at(end, request(&mut input)).await? {
            Ok(request) => request,
            Err((status, message)) => {
                let response = webapi::Response {
                    status,
                    body:
                        json!({"jsonrpc":"2.0","id":null,"error":{"code":-32600,"message":message}})
                            .to_string()
                            .into_bytes(),
                    content_type: "application/json",
                };
                timeout_at(
                    end,
                    write_reply(input.get_mut(), response, true, false, false),
                )
                .await??;
                break;
            }
        };
        let head = request.method == "HEAD";
        let mut keep_alive = request.keep_alive;
        let http11 = request.http11;
        let (response, _permit) = if let Some(response) = webapi::method_response(&request.method) {
            (response, None)
        } else if let Ok(permit) = handler.slots.clone().try_acquire_owned() {
            let handler = handler.clone();
            let job = tokio::task::spawn_blocking(move || {
                (handler.respond(request, end.into_std()), Some(permit))
            });
            timeout_at(end, job).await?.map_err(io::Error::other)?
        } else {
            keep_alive = false;
            (webapi::Response::text(503, "HTTP RPC workers busy"), None)
        };
        timeout_at(
            end,
            write_reply(input.get_mut(), response, http11, keep_alive, head),
        )
        .await??;
        if !keep_alive {
            break;
        }
    }
    Ok(())
}

async fn write_reply(
    stream: &mut TcpStream,
    response: webapi::Response,
    http11: bool,
    keep_alive: bool,
    head: bool,
) -> io::Result<()> {
    let version = if http11 { "1.1" } else { "1.0" };
    let connection = match (http11, keep_alive) {
        (_, false) => "Connection: close\r\n",
        (false, true) => "Connection: keep-alive\r\n",
        (true, true) => "",
    };
    let reason = match response.status {
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        413 => "Content Too Large",
        417 => "Expectation Failed",
        503 => "Service Unavailable",
        _ => "Error",
    };
    let length = if response.status == 204 {
        String::new()
    } else {
        format!("Content-Length: {}\r\n", response.body.len())
    };
    let headers = format!(
        "HTTP/{version} {} {reason}\r\nContent-Type: {}\r\n{length}{connection}Access-Control-Allow-Origin: *\r\nAccess-Control-Allow-Methods: GET, HEAD, POST, OPTIONS\r\nAccess-Control-Allow-Headers: Content-Type\r\nCache-Control: no-cache, no-store\r\n\r\n",
        response.status, response.content_type
    );
    stream.write_all(headers.as_bytes()).await?;
    if !head {
        stream.write_all(&response.body).await?;
    }
    Ok(())
}

async fn listen(
    listener: TcpListener,
    handler: Arc<Handler>,
    budget: Duration,
    max_connections: usize,
    mut stop: oneshot::Receiver<()>,
) {
    let mut sockets = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            _ = &mut stop => break,
            Some(_) = sockets.join_next(), if !sockets.is_empty() => {},
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) if sockets.len() < max_connections => {
                    sockets.spawn(serve(stream, handler.clone(), budget));
                }
                Ok(_) => {}
                Err(_) => {
                    tokio::select! {
                        _ = &mut stop => break,
                        _ = sleep(Duration::from_millis(50)) => {},
                    }
                }
            },
        }
    }
    sockets.shutdown().await;
}

pub struct HttpServer {
    address: String,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}
impl HttpServer {
    pub const DEFAULT_MAX_CONNECTIONS: usize = 8;

    pub fn bind(address: &str, node: Arc<Mutex<Node>>) -> Result<Self> {
        Self::bind_with_limit(address, node, Self::DEFAULT_MAX_CONNECTIONS)
    }

    pub fn bind_with_limit(
        address: &str,
        node: Arc<Mutex<Node>>,
        max_connections: usize,
    ) -> Result<Self> {
        Self::bind_with_limits(address, node, DEFAULT_TIMEOUT, max_connections)
    }

    /// Bound socket idle time and each complete request/response separately.
    pub fn bind_with_timeout(
        address: &str,
        node: Arc<Mutex<Node>>,
        timeout: Duration,
    ) -> Result<Self> {
        Self::bind_with_limits(address, node, timeout, Self::DEFAULT_MAX_CONNECTIONS)
    }

    fn bind_with_limits(
        address: &str,
        node: Arc<Mutex<Node>>,
        timeout: Duration,
        max_connections: usize,
    ) -> Result<Self> {
        if timeout.is_zero() || Instant::now().checked_add(timeout).is_none() {
            return Err(error("invalid HTTP timeout"));
        }
        if max_connections == 0 {
            return Err(error("HttpServer.max_connections must be positive"));
        }
        let listener = std::net::TcpListener::bind(address)?;
        let address = listener.local_addr()?.to_string();
        listener.set_nonblocking(true)?;
        let cache = node
            .lock()
            .map_err(|_| error("node lock poisoned"))?
            .rpc_cache
            .clone();
        let workers = max_connections.min(MAX_RPC_WORKERS);
        let handler = Arc::new(Handler {
            node,
            cache,
            slots: Arc::new(Semaphore::new(workers)),
        });
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .enable_time()
            .max_blocking_threads(workers)
            .thread_name("mmx-http-rpc")
            .build()?;
        let listener = {
            let _runtime = runtime.enter();
            TcpListener::from_std(listener)?
        };
        let (stop, stopped) = oneshot::channel();
        let thread = thread::Builder::new()
            .name("mmx-http".into())
            .spawn(move || {
                runtime.block_on(listen(listener, handler, timeout, max_connections, stopped));
            })?;
        Ok(Self {
            address,
            stop: Some(stop),
            thread: Some(thread),
        })
    }

    pub fn address(&self) -> &str {
        &self.address
    }

    pub fn shutdown(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
impl Drop for HttpServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}
