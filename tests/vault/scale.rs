use super::*;
use std::{fs, os::unix::fs::MetadataExt, time::Instant};

fn finance() -> DbSchema {
    DbSchema::new(1)
        .add_model(
            Model::closed("accounts")
                .primary_key("id", Type::Text)
                .required("name", Type::Text)
                .required("currency", Type::Text),
        )
        .add_model(
            Model::closed("transactions")
                .primary_key("id", Type::Text)
                .required("account", Type::reference("accounts"))
                .required("date", Type::Date)
                .required("payee", Type::Text)
                .required("cents", Type::Integer)
                .index("account")
                .index("date"),
        )
        .add_model(
            Model::closed("prices")
                .primary_key("id", Type::Text)
                .required("symbol", Type::Text)
                .required("date", Type::Date)
                .required("price", Type::Decimal)
                .index("symbol"),
        )
        .build()
        .unwrap()
}

// An odd multiplier permutes 128-bit values without collisions.
fn id(i: usize) -> String {
    let n = (i as u128 + 1).wrapping_mul(0x9e3779b97f4a7c15f39cc0605cedc835);
    format!("{n:032x}")
}

fn rows() -> Vec<Edit> {
    let date = |day| {
        (chrono::NaiveDate::from_ymd_opt(2015, 1, 1).unwrap() + chrono::Days::new(day as u64))
            .to_string()
    };
    let mut edits = Vec::with_capacity(100_000);
    for i in 0..100 {
        edits.push(Edit::put(
            "accounts",
            json!({
                "id":id(80_000+i), "name":format!("Account {i}"), "currency":"USD"
            }),
        ));
    }
    for i in 0..80_000_usize {
        edits.push(Edit::put(
            "transactions",
            json!({
                "id":id(i), "account":id(80_000+i%100), "date":date(i/20),
                "payee":format!("Merchant {}",i%317), "cents":-((i as i64*137)%50000+1)
            }),
        ));
    }
    for i in 0..19_900_usize {
        edits.push(Edit::put(
            "prices",
            json!({
                "id":id(80_100+i), "symbol":format!("Fund{}",i%5), "date":date(i/5),
                "price":format!("{}.{:02}",100+i/500,i%100)
            }),
        ));
    }
    edits
}

fn allocated(path: &Path) -> u64 {
    let meta = path.symlink_metadata().unwrap();
    let mut bytes = meta.blocks() * 512;
    if meta.is_dir() {
        for entry in fs::read_dir(path).unwrap() {
            bytes += allocated(&entry.unwrap().path());
        }
    }
    bytes
}

fn peak_rss() -> u64 {
    let mut usage = std::mem::MaybeUninit::uninit();
    // SAFETY: getrusage initializes the supplied struct on success.
    let rss = unsafe {
        assert_eq!(libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()), 0);
        usage.assume_init().ru_maxrss as u64
    };
    #[cfg(target_os = "linux")]
    let rss = rss * 1024;
    rss
}

fn timed<T>(label: &str, run: impl FnOnce() -> T) -> T {
    let start = Instant::now();
    let result = run();
    report(label, start.elapsed());
    result
}

fn report(label: &str, elapsed: std::time::Duration) {
    println!(
        "{label}: {elapsed:?}, process peak RSS so far: {} bytes",
        peak_rss()
    );
}

#[test]
#[ignore = "100,000 encrypted rows on disk"]
fn encrypted_vault() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("finance");
    let schema = finance();
    let opts = || Options::password("scale fixture".into());
    let open = || Vault::open(&path, schema.clone(), opts()).unwrap();
    let vault = timed("create", || {
        Vault::create(&path, schema.clone(), opts(), ObjectFormat::Sha256).unwrap()
    });
    let apply = |v: &Vault, edits| {
        v.db()
            .apply(v.db().view().revision(), edits)
            .unwrap()
            .changed
    };
    let input = rows();
    assert_eq!(timed("insert", || apply(&vault, input)), 100_000);
    let save = |label: &str, v: &Vault| {
        let prior = v.head();
        let head = timed(label, || v.save().unwrap());
        assert_ne!(head, prior);
        assert_eq!(v.head(), head);
        assert!(v.changes().is_empty());
        println!("allocated vault bytes after {label}: {}", allocated(&path));
        head
    };
    let first = save("first save", &vault);
    #[cfg(feature = "remote")]
    {
        let host = super::remote::server::Host::new("sha256");
        vault.push(&host.remote()).unwrap();
        assert_eq!(host.head(), first.to_string());
        println!("first push request bytes: {}", host.upload_bytes());
    }
    drop(vault);
    let vault = timed("warm open", open);
    assert_eq!(vault.head(), first);
    let edit = |v: &Vault, start, count| {
        let edits = (start..start + count)
            .map(|i| Edit::update("transactions", &id(i), json!({"cents":i+1})))
            .collect();
        assert_eq!(timed(&format!("edit {count}"), || apply(v, edits)), count);
        save(&format!("save {count}"), v)
    };
    let verify = |v: &Vault, count| {
        let tx = v.db().view().collection("transactions").unwrap();
        for i in 0..count {
            assert_eq!(tx.get(&id(i)).unwrap().unwrap()["cents"], i + 1);
        }
    };
    let single = edit(&vault, 0, 1);
    drop(vault);
    let vault = open();
    assert_eq!(vault.head(), single);
    verify(&vault, 1);
    let batch = edit(&vault, 1, 1000);
    drop(vault);
    let vault = open();
    assert_eq!(vault.head(), batch);
    verify(&vault, 1001);
    let view = vault.db().view();
    let collection = |name| view.collection(name).unwrap();
    assert_eq!(collection("accounts").find().iter().unwrap().count(), 100);
    assert_eq!(collection("prices").find().iter().unwrap().count(), 19_900);
    let tx = collection("transactions");
    let account = id(80_000);
    let matches = timed("account query", || {
        tx.find().where_eq("account", &account).collect().unwrap()
    });
    assert_eq!(matches.len(), 800);
    assert!(matches.iter().all(|row| row["account"] == account));
    let mut elapsed = std::time::Duration::ZERO;
    let mut cursor = String::new();
    let mut seen = 0;
    loop {
        let start = Instant::now();
        let page: Vec<_> = tx.find().after(&cursor).iter().unwrap().take(500).collect();
        elapsed += start.elapsed();
        if page.is_empty() {
            break;
        }
        for row in page {
            let current = row["id"].as_str().unwrap();
            assert!(current > cursor.as_str());
            current.clone_into(&mut cursor);
            seen += 1;
        }
    }
    assert_eq!(seen, 80_000);
    report("page transactions (500 per page)", elapsed);

    drop(vault);
    println!("allocated before compact: {}", allocated(&path));
    timed("compact", || Vault::compact(&path).unwrap());
    println!("allocated after compact: {}", allocated(&path));
    verify(&open(), 1001);
}

// Compare identical encrypted documents with and without nested link checks.
#[test]
#[ignore = "100,000 transactions with three movements each"]
fn movement_links() {
    for linked in [false, true] {
        let kind = if linked {
            Type::reference("accounts")
        } else {
            Type::Text
        };
        let schema = DbSchema::new(1)
            .add_model(Model::closed("accounts").primary_key("id", Type::Text))
            .add_model(
                Model::closed("transactions")
                    .primary_key("id", Type::Text)
                    .required("note", Type::Text)
                    .required(
                        "movements",
                        Type::array(Type::closed_object().required("account", kind)),
                    ),
            )
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ledger");
        let opts = || Options::password("scale fixture".into());
        let v = Vault::create(&path, schema.clone(), opts(), ObjectFormat::Sha256).unwrap();
        let mut edits: Vec<_> = (0..100)
            .map(|i| Edit::put("accounts", json!({"id":id(i)})))
            .collect();
        for i in 0..100_000 {
            let movements: Vec<_> = (0..3).map(|j| json!({"account":id((i+j)%100)})).collect();
            edits.push(Edit::put(
                "transactions",
                json!({"id":id(i),"note":"","movements":movements}),
            ));
        }
        v.db().apply(v.db().view().revision(), edits).unwrap();
        let head = v.save().unwrap();
        drop(v);
        let label = if linked { "references" } else { "text" };
        let v = timed(&format!("{label} open"), || {
            Vault::open(&path, schema.clone(), opts()).unwrap()
        });
        assert_eq!(v.head(), head);
        let edit = Edit::update("transactions", &id(0), json!({"note":"edited"}));
        timed(&format!("{label} edit"), || {
            v.db().apply(v.db().view().revision(), vec![edit]).unwrap()
        });
        let next = timed(&format!("{label} save"), || v.save().unwrap());
        assert_ne!(head, next);
        drop(v);
        if linked {
            let second = DbSchema::from(&schema)
                .version(2)
                .change_model("accounts", |m| m.unique("id"))
                .build()
                .unwrap();
            let third = DbSchema::from(&second)
                .version(3)
                .rename_field("transactions", "note", "memo")
                .build()
                .unwrap();
            let upgraded = timed("open versions 1 to 3", || {
                Vault::open(&path, third, opts()).unwrap()
            });
            assert_eq!(
                upgraded
                    .db()
                    .view()
                    .collection("transactions")
                    .unwrap()
                    .get(&id(0))
                    .unwrap()
                    .unwrap()["memo"],
                "edited"
            );
        }
    }
}
