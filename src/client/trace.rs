use super::*;
use std::cell::Cell;

thread_local! {
    static BASES:Cell<usize>=const{Cell::new(0)};
    static SEALS:Cell<usize>=const {Cell::new(0)};
    static OUTPUTS:Cell<usize>=const {Cell::new(0)};
    static DERIVES:Cell<usize>=const {Cell::new(0)};
    static DECRYPTS:Cell<usize>=const {Cell::new(0)};
    static NEXT:Cell<Option<u8>>=const {Cell::new(None)};
}
pub(super) fn base_created() {
    BASES.set(BASES.get() + 1);
}
#[cfg(all(feature = "local-git", target_os = "linux"))]
pub(crate) fn bases() -> usize {
    BASES.get()
}
pub(crate) fn reset() {
    BASES.set(0);
    SEALS.set(0);
    OUTPUTS.set(0);
    DERIVES.set(0);
    DECRYPTS.set(0);
}
pub(crate) fn seals() -> usize {
    SEALS.get()
}
pub(crate) fn outputs() -> usize {
    OUTPUTS.get()
}
pub(crate) fn derivations() -> usize {
    DERIVES.get()
}
pub(crate) fn decryptions() -> usize {
    DECRYPTS.get()
}
pub(super) fn sealed() {
    SEALS.set(seals() + 1);
}
pub(super) fn output() {
    OUTPUTS.set(outputs() + 1);
}
pub(super) fn derived() {
    DERIVES.set(derivations() + 1);
}
pub(super) fn decrypted() {
    DECRYPTS.set(decryptions() + 1);
}

pub(crate) fn fixed<T>(run: impl FnOnce() -> T) -> T {
    fixed_from(1, run)
}

pub(crate) fn fixed_from<T>(first: u8, run: impl FnOnce() -> T) -> T {
    struct Restore(Option<u8>);
    impl Drop for Restore {
        fn drop(&mut self) {
            NEXT.set(self.0);
        }
    }
    let _reset = Restore(NEXT.replace(Some(first)));
    run()
}
pub(super) fn entropy(bytes: &mut [u8]) -> Option<Result<()>> {
    let n = NEXT.get()?;
    if n == 0 {
        return Some(Err(RandomUnavailable));
    }
    NEXT.set(Some(n.wrapping_add(1)));
    bytes.fill(n);
    Some(Ok(()))
}
pub(super) fn passed<F: Fn()>(_: F) {
    let name = std::any::type_name::<F>()
        .strip_prefix("json_vault::")
        .and_then(|path| path.strip_suffix("::{{closure}}"))
        .expect("unexpected test identity");
    #[cfg(target_arch = "wasm32")]
    {
        use wasm_bindgen::prelude::*;
        #[wasm_bindgen]
        extern "C" {
            fn vault_test_passed(name: &str);
        }
        vault_test_passed(name);
    }
    #[cfg(not(target_arch = "wasm32"))]
    let _ = name;
}

pub(super) fn unavailable<T>(run: impl FnOnce() -> T) -> T {
    fixed(|| {
        NEXT.set(Some(0));
        run()
    })
}
