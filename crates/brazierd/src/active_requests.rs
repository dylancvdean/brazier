use std::{
    collections::HashMap,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex, Weak},
    task::{Context, Poll},
};

use axum::{body::Body, response::Response};
use http_body::{Body as HttpBody, Frame, SizeHint};
use tokio::sync::watch;

#[derive(Default)]
pub struct ClientRequests(Mutex<HashMap<String, Requests>>);

impl ClientRequests {
    pub(crate) fn register(&self, id: &str) -> Permit {
        let mut clients = self.0.lock().unwrap();
        clients.retain(|_, requests| requests.prune());
        clients.entry(id.to_owned()).or_default().register()
    }

    pub(crate) fn cancel(&self, id: &str) {
        if let Some(requests) = self.0.lock().unwrap().remove(id) {
            requests.cancel();
        }
    }
}

#[derive(Default)]
pub(crate) struct Requests(Vec<Weak<watch::Sender<bool>>>);

impl Requests {
    fn prune(&mut self) -> bool {
        self.0.retain(|request| request.strong_count() != 0);
        !self.0.is_empty()
    }

    pub(crate) fn register(&mut self) -> Permit {
        self.prune();
        let (sender, mut receiver) = watch::channel(false);
        let sender = Arc::new(sender);
        self.0.push(Arc::downgrade(&sender));
        Permit {
            _sender: sender,
            signal: Box::pin(async move {
                let _ = receiver.wait_for(|cancelled| *cancelled).await;
            }),
        }
    }

    pub(crate) fn cancel(self) {
        for request in self.0.into_iter().filter_map(|request| request.upgrade()) {
            request.send_replace(true);
        }
    }
}

pub(crate) struct Permit {
    _sender: Arc<watch::Sender<bool>>,
    signal: Pin<Box<dyn Future<Output = ()> + Send>>,
}

impl Permit {
    pub(crate) async fn cancelled(&mut self) {
        self.signal.as_mut().await;
    }

    pub(crate) fn protect(self, response: Response) -> Response {
        response.map(|body| {
            Body::new(ProtectedBody {
                body,
                permit: self,
                ended: false,
            })
        })
    }
}

struct ProtectedBody {
    body: Body,
    permit: Permit,
    ended: bool,
}

impl HttpBody for ProtectedBody {
    type Data = axum::body::Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        if self.ended {
            return Poll::Ready(None);
        }
        if self.permit.signal.as_mut().poll(cx).is_ready() {
            self.ended = true;
            return Poll::Ready(Some(Err(axum::Error::new(std::io::Error::from(
                std::io::ErrorKind::ConnectionAborted,
            )))));
        }
        Pin::new(&mut self.body).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.ended || self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}
