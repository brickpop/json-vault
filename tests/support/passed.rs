// Take the compiled path from the final closure in the test itself.
pub fn check<F: Fn()>(_: F) {
    let name = std::any::type_name::<F>()
        .strip_suffix("::{{closure}}")
        .expect("unexpected test identity");
    #[cfg(target_arch = "wasm32")]
    RESULTS.with_borrow_mut(|out| {
        out.push_str(name);
        out.push('\n');
    });
    #[cfg(not(target_arch = "wasm32"))]
    println!("completed {name}");
}

// Bare WASM has no stdout. Node reads the names only after main returns zero.
#[cfg(target_arch = "wasm32")]
thread_local! { static RESULTS:std::cell::RefCell<String>=const{std::cell::RefCell::new(String::new())}; }

#[cfg(target_arch = "wasm32")]
#[unsafe(no_mangle)]
pub extern "C" fn session_results() -> u64 {
    RESULTS.with_borrow(|out| ((out.len() as u64) << 32) | out.as_ptr() as u64)
}
