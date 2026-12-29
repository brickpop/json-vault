mod catalog;
use catalog::*;
use json_vault::{Remote, Vault};
fn main() {
    let mut args = std::env::args().skip(1);
    let remote = Remote::new(
        &args.next().unwrap(),
        &std::io::stdin().lines().next().unwrap().unwrap(),
    )
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let v = Vault::download(
        &remote,
        &dir.path().join("notes"),
        schema(),
        options(args.next().unwrap() == "true"),
    )
    .unwrap();
    assert!(has(v.db(), "browser"));
    put(v.db(), "desktop");
    assert_eq!(v.save().unwrap(), v.push(&remote).unwrap());
}
