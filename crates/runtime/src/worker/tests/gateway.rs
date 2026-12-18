//! The only host reachable by the worker tests is this in-process HTTP fixture.
use super::*;
use http_body_util::{BodyExt, Full};
use hyper::{
    Request, Response,
    body::{Bytes, Incoming},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use std::{convert::Infallible, net::TcpListener, sync::mpsc};
use tokio::sync::oneshot;

pub struct Gateway {
    pub addr: SocketAddr,
    incoming: mpsc::Receiver<Prompt>,
    shutdown: Option<oneshot::Sender<()>>,
    handle: Option<JoinHandle<()>>,
}

pub struct Prompt {
    pub input: Value,
    reply: oneshot::Sender<Value>,
}

impl Prompt {
    pub fn output(&self, call_id: &str) -> Value {
        let item = self
            .input
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["type"] == "function_call_output" && item["call_id"] == call_id)
            .expect("missing durable tool output");
        serde_json::from_str(item["output"].as_str().unwrap()).unwrap()
    }

    pub fn text(self, text: &str) {
        self.reply
            .send(json!({"status":"completed","output":[{
                "type":"message","role":"assistant","content":[{"type":"output_text","text":text}]
            }]}))
            .unwrap();
    }

    pub fn call(self, call_id: &str, name: &str, args: Value) {
        self.reply
            .send(json!({"status":"completed","output":[{
                "type":"function_call","name":name,"arguments":args.to_string(),"call_id":call_id
            }]}))
            .unwrap();
    }
}

impl Gateway {
    pub fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let (send, incoming) = mpsc::channel();
        let (shutdown, mut closed) = oneshot::channel();
        let handle = thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async move {
                    let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                    loop {
                        let accepted = tokio::select! {
                            _ = &mut closed => break,
                            socket = listener.accept() => socket.unwrap().0
                        };
                        let tx = send.clone();
                        let service = service_fn(move |request: Request<Incoming>| {
                            let tx = tx.clone();
                            async move {
                                assert_eq!(request.method(), "POST");
                                assert_eq!(
                                    request.headers()["authorization"],
                                    format!("Bearer {KEY}")
                                );
                                let bytes = request.into_body().collect().await.unwrap().to_bytes();
                                let mut body: Value = serde_json::from_slice(&bytes).unwrap();
                                assert_eq!(body["model"], MODEL);
                                assert_eq!(body["stream"], false);
                                assert_eq!(body["store"], false);
                                assert_eq!(body["parallel_tool_calls"], false);
                                assert!(!body.to_string().contains(KEY));
                                let (reply, response) = oneshot::channel();
                                tx.send(Prompt {
                                    input: body["input"].take(),
                                    reply,
                                })
                                .unwrap();
                                let result = response.await.unwrap_or(Value::Null);
                                Ok::<_, Infallible>(
                                    Response::builder()
                                        .header("content-type", "application/json")
                                        .body(Full::new(Bytes::from(result.to_string())))
                                        .unwrap(),
                                )
                            }
                        });
                        tokio::spawn(async move {
                            // A terminated peer is expected during the crash test.
                            let _ = http1::Builder::new()
                                .keep_alive(false)
                                .serve_connection(TokioIo::new(accepted), service)
                                .await;
                        });
                    }
                });
        });
        Self {
            addr,
            incoming,
            shutdown: Some(shutdown),
            handle: Some(handle),
        }
    }

    pub fn next(&self) -> Prompt {
        self.incoming
            .recv_timeout(Duration::from_secs(6))
            .expect("expected a Responses request")
    }

    pub fn idle(&self) {
        assert!(matches!(
            self.incoming.recv_timeout(IDLE * 2),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        let _ = self.shutdown.take().unwrap().send(());
        self.handle.take().unwrap().join().unwrap();
    }
}
