use std::{any::TypeId, future::Future, marker::PhantomData, pin::Pin};

use crate::operation::{Operation, OperationInfo};
use crate::{
    context::Context,
    error::FrameworkResult,
    middleware::{Middleware, policy},
};

use super::binding::TransportBindings;

pub struct OperationDef<O: Operation> {
    pub info: OperationInfo,
    pub middlewares: Vec<Middleware>,
    pub required_state: Vec<(TypeId, &'static str)>,
    bindings: TransportBindings,
    marker: PhantomData<fn() -> O>,
}

impl<O: Operation> OperationDef<O> {
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            info: OperationInfo::new(id),
            middlewares: Vec::new(),
            required_state: Vec::new(),
            bindings: TransportBindings::default(),
            marker: PhantomData,
        }
    }

    pub fn summary(mut self, value: impl Into<String>) -> Self {
        self.info = self.info.summary(value);
        self
    }

    pub fn description(mut self, value: impl Into<String>) -> Self {
        self.info = self.info.description(value);
        self
    }

    pub fn tag(mut self, value: impl Into<String>) -> Self {
        self.info = self.info.tag(value);
        self
    }

    pub fn deprecated(mut self, value: bool) -> Self {
        self.info = self.info.deprecated(value);
        self
    }

    pub fn hidden(mut self, value: bool) -> Self {
        self.info = self.info.hidden(value);
        self
    }

    pub fn public(mut self) -> Self {
        self.info.is_public = true;
        self
    }

    /// Around-middleware: can inspect/replace the result and run code after the handler.
    pub fn middleware(mut self, mw: Middleware) -> Self {
        self.middlewares.push(mw);
        self
    }

    /// Before-only hook (back-compat). Returning `Err` short-circuits.
    pub fn policy<F>(mut self, f: F) -> Self
    where
        F: for<'a> Fn(
                &'a OperationInfo,
                &'a Context,
            )
                -> Pin<Box<dyn Future<Output = FrameworkResult<()>> + Send + 'a>>
            + Send
            + Sync
            + 'static,
    {
        self.middlewares.push(policy(f));
        self
    }

    /// Declares that this operation needs application state of type `T`
    /// (read via `Context::state::<T>()` in the handler or middleware).
    ///
    /// The requirement is checked at startup by
    /// `Application::validate_state`, which `HttpServer` runs before serving,
    /// so a missing `Application::state(...)` registration fails fast instead
    /// of surfacing as a per-request `500` on first use. Declaration is
    /// opt-in: operations that never call `requires_state` are unchecked.
    pub fn requires_state<T: Send + Sync + 'static>(mut self) -> Self {
        let required = (TypeId::of::<T>(), std::any::type_name::<T>());
        if !self.required_state.contains(&required) {
            self.required_state.push(required);
        }
        self
    }

    pub(crate) fn get_binding<T: 'static>(&self) -> Option<&T> {
        self.bindings.get::<T>()
    }

    pub(crate) fn get_binding_mut<T: Default + Send + Sync + 'static>(&mut self) -> &mut T {
        self.bindings.get_or_insert_default::<T>()
    }
}
