use json_vault::store::{Registration, Store, StoreError};
use std::cell::Cell;

// Both registrations see the same installation. Only the registration changes.
pub(super) struct Switch<S> {
    store: S,
    alternate: Registration,
    switched: Cell<bool>,
    alternate_access: Cell<bool>,
}

impl<S: Store + 'static> Store for Switch<S> {
    type Condition = S::Condition;
    type Plan = S::Plan;
    type Receipt = S::Receipt;
    type Guard<'a>
        = S::Guard<'a>
    where
        Self: 'a;

    fn registration(&self) -> &Registration {
        if self.switched.get() {
            &self.alternate
        } else {
            self.store.registration()
        }
    }

    fn scope(&self) -> [u8; 16] {
        self.store.scope()
    }

    fn with_exclusive<R>(
        &self,
        f: impl FnOnce(&mut Self::Guard<'_>) -> R,
    ) -> Result<R, StoreError> {
        if self.switched.get() {
            self.alternate_access.set(true);
        }
        self.store.with_exclusive(f)
    }
}

impl<S> Switch<S> {
    pub(super) fn new(store: S) -> Self {
        Self {
            store,
            alternate: Registration::default(),
            switched: Cell::new(false),
            alternate_access: Cell::new(false),
        }
    }
    pub(super) fn redirect(&self) {
        self.switched.set(true);
    }
    pub(super) fn restore(&self) {
        assert!(self.switched.get());
        assert!(!self.alternate_access.get());
        self.switched.set(false);
    }
}
