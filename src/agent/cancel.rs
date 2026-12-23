//! A flag shared between the UI and a running agent turn.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Default, Debug)]
pub struct Cancel {
    set: Arc<AtomicBool>,
    parent: Option<Arc<Cancel>>,
}

impl Cancel {
    /// A flag that is also set when this one is.
    pub fn child(&self) -> Cancel {
        Cancel { set: Arc::default(), parent: Some(Arc::new(self.clone())) }
    }
    pub fn cancel(&self) {
        self.set.store(true, Ordering::SeqCst);
    }
    pub fn is_cancelled(&self) -> bool {
        self.set.load(Ordering::SeqCst) || self.parent.as_ref().is_some_and(|p| p.is_cancelled())
    }
}
