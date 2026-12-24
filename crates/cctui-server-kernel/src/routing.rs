//! `axum::routing` with each handler's type erased where it is registered.
//!
//! axum wraps a handler in about ten generic layers, and for each of them the
//! compiler proves again that everything the handler awaits is `Send`. Here
//! those layers exist once, over one boxed handler type.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use axum::extract::Request;
use axum::handler::Handler;
use axum::response::Response;
use axum::routing::{self, MethodRouter};

type ResponseFuture = Pin<Box<dyn Future<Output = Response> + Send>>;

pub struct Erased<S>(Arc<dyn Fn(Request, S) -> ResponseFuture + Send + Sync>);

impl<S> Clone for Erased<S> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<S: 'static> Handler<(), S> for Erased<S> {
    type Future = ResponseFuture;

    fn call(self, request: Request, state: S) -> ResponseFuture {
        (self.0)(request, state)
    }
}

/// For the further methods of a route: `get(list).post(erase(create))`.
pub fn erase<H, T, S>(handler: H) -> Erased<S>
where
    H: Handler<T, S>,
    T: 'static,
    S: 'static,
{
    Erased(Arc::new(move |request, state| Box::pin(handler.clone().call(request, state))))
}

macro_rules! methods {
    ($($name:ident),*) => {$(
        pub fn $name<H, T, S>(handler: H) -> MethodRouter<S>
        where
            H: Handler<T, S>,
            T: 'static,
            S: Clone + Send + Sync + 'static,
        {
            routing::$name(erase(handler))
        }
    )*};
}

methods!(any, delete, get, patch, post, put);
