//! Observe complete write inputs, including temporary files lost to cleanup.
use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use flate2::{Decompress, FlushDecompress, Status};
use std::cell::Cell;

thread_local! {
    static WRITES:Cell<usize>=const{Cell::new(0)};
    static ACTIVE:Cell<bool>=const{Cell::new(false)};
}
pub(super) fn reset() {
    WRITES.set(0)
}
pub(super) fn writes() -> usize {
    WRITES.get()
}

const COLLECTION: &str = "private-collection-canary";
const FIELD: &str = "private-field-canary";
const VALUE: &str = "private-value-canary";
const ABANDONED: u8 = 0x40;
const INSTALLED: u8 = 1;
const LIMIT: usize = 64 * 1024;
#[derive(Debug, PartialEq)]
enum Fault {
    PrivateData,
    InvalidObject,
}
fn canaries() -> Vec<Vec<u8>> {
    // Genesis requests vault, slot, salt and then the 32-byte data key.
    let mut markers = vec![
        password().into_bytes(),
        COLLECTION.as_bytes().to_vec(),
        FIELD.as_bytes().to_vec(),
        VALUE.as_bytes().to_vec(),
    ];
    for first in [ABANDONED, INSTALLED] {
        let key = [first + 3; 32];
        markers.extend([
            key.to_vec(),
            crate::serialization::hex(key).into_bytes(),
            URL_SAFE_NO_PAD.encode(key).into_bytes(),
        ]);
    }
    markers
}
fn raw(bytes: &[u8]) -> std::result::Result<(), Fault> {
    for marker in canaries() {
        if bytes.windows(marker.len()).any(|part| part == marker) {
            return Err(Fault::PrivateData);
        }
    }
    Ok(())
}
fn scan(bytes: &[u8], compressed: bool) -> std::result::Result<(), Fault> {
    raw(bytes)?;
    if compressed {
        let mut output = vec![0; LIMIT];
        let mut z = Decompress::new(true);
        let status = z
            .decompress(bytes, &mut output, FlushDecompress::Finish)
            .map_err(|_| Fault::InvalidObject)?;
        if status != Status::StreamEnd || z.total_in() != bytes.len() as u64 {
            return Err(Fault::InvalidObject);
        }
        raw(&output[..z.total_out() as usize])?;
    }
    Ok(())
}
fn reference(bytes: &[u8]) -> bool {
    bytes.len() == 65 && bytes[64] == b'\n' && graph::id(&bytes[..64]).is_ok()
}
pub(in crate::persistence::local_git) fn observe(name: &str, bytes: &[u8]) {
    WRITES.set(writes() + 1);
    if ACTIVE.get() {
        raw(name.as_bytes()).unwrap();
        scan(bytes, name.len() == 32 && !reference(bytes)).unwrap();
    }
}
#[derive(Default)]
struct Inventory {
    stages: usize,
    objects: usize,
    temporary_objects: usize,
    temporary_refs: usize,
}
impl Inventory {
    fn inspect(&mut self, root: &Path) {
        for entry in fs::read_dir(root).unwrap() {
            let p = entry.unwrap().path();
            let name = p.file_name().unwrap().as_encoded_bytes();
            raw(name).unwrap();
            if p.is_dir() {
                self.stages += usize::from(name.starts_with(b".vault-stage-"));
                self.inspect(&p);
                continue;
            }
            assert!(fs::metadata(&p).unwrap().len() <= LIMIT as u64);
            let bytes = fs::read(&p).unwrap();
            let temp = root.ends_with("jv-tmp");
            let object = root.parent().unwrap().ends_with("objects");
            self.objects += usize::from(object);
            self.temporary_objects += usize::from(temp && !reference(&bytes));
            self.temporary_refs += usize::from(temp && reference(&bytes));
            scan(&bytes, object || (temp && !reference(&bytes))).unwrap();
        }
    }
}

#[test]
fn raw_and_inflated_controls() {
    for marker in canaries() {
        let mut z = ZlibEncoder::new(vec![], Compression::fast());
        z.write_all(&marker).unwrap();
        let compressed = z.finish().unwrap();
        assert_eq!(scan(&marker, false), Err(Fault::PrivateData));
        assert_eq!(scan(&compressed, true), Err(Fault::PrivateData));
        assert_eq!(
            scan(&compressed[..compressed.len() - 1], true),
            Err(Fault::InvalidObject)
        );
    }
}

#[test]
fn observe_before_rename_and_inspect_remnants() {
    let s = Scratch::new();
    let g = LocalGit::qualify(&s.0).unwrap();
    let catalog = || {
        DbSchema::new(1)
            .add_model(
                Model::closed(COLLECTION)
                    .primary_key("id", Type::Text)
                    .required(FIELD, Type::Text),
            )
            .build()
            .unwrap()
    };
    let doc = |id: &str| json!({"id":id,FIELD:VALUE});
    let source = Database::memory(catalog(), vec![(COLLECTION, doc("a"))]).unwrap();
    let allow = |name: &str, id: &str| name == COLLECTION && matches!(id, "a" | "b");
    let prepare = || {
        g.prepare_encrypted_create(NAME, &source.view(), password(), allow)
            .unwrap()
    };
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            ACTIVE.set(false);
            inject(0);
        }
    }
    let _guard = Restore;
    ACTIVE.set(true);
    reset();
    inject(4);
    crate::client::trace::fixed_from(ABANDONED, || {
        let p = prepare();
        assert!(p.vault_id() == [ABANDONED; 16]);
        raw(&p.receipt().to_bytes()).unwrap();
        assert_eq!(p.publish(), Err(P::Rejected(E::Storage(Io))));
    });
    assert_eq!(writes(), 4);
    inject(0);
    crate::client::trace::fixed_from(INSTALLED, || {
        let p = prepare();
        let v = p.vault_id();
        assert!(v == [INSTALLED; 16]);
        raw(&p.receipt().to_bytes()).unwrap();
        raw(format!("{p:?} {:?}", p.receipt()).as_bytes()).unwrap();
        let a = p.publish().unwrap();
        let (db, base) = g
            .open_encrypted(NAME, v, &a, password(), catalog(), Limits::default())
            .unwrap();
        let rev = db
            .apply(db.view().revision(), vec![Edit::put(COLLECTION, doc("b"))])
            .unwrap()
            .revision;
        for fail in [true, false] {
            let p = base.prepare_save(rev.clone(), allow).unwrap().unwrap();
            raw(&p.receipt().to_bytes()).unwrap();
            raw(format!("{a:?} {base:?} {p:?}").as_bytes()).unwrap();
            reset();
            inject(if fail { 24 } else { 0 });
            let result = p.publish();
            assert_eq!(writes(), 5);
            if fail {
                assert_eq!(result, Err(P::Rejected(E::Storage(Io))))
            } else {
                result.unwrap();
            }
        }
    });
    let mut inventory = Inventory::default();
    inventory.inspect(&s.0);
    assert_eq!(inventory.stages, 1);
    assert_eq!(inventory.objects, 12);
    assert_eq!(inventory.temporary_objects, 1);
    assert_eq!(inventory.temporary_refs, 1);
}
