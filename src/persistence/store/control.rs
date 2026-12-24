//! Private fixture observations. Counts are separate from installation identity.
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Phase {
    First,
    Before,
    After,
}
#[derive(Default)]
pub(crate) struct Events {
    staged: AtomicUsize,
    switched: AtomicUsize,
}
impl Events {
    pub fn reach(&self, operation: Id, phase: Phase) -> Result<()> {
        match phase {
            Phase::First => {
                self.staged.fetch_add(1, Ordering::Relaxed);
            }
            Phase::After => {
                self.switched.fetch_add(1, Ordering::Relaxed);
            }
            Phase::Before => {}
        }
        GATE.with_borrow(|gate| {
            if let Some(gate) = gate
                && gate.expected == phase
            {
                gate.reached.send((operation, phase)).map_err(|_| Io)?;
                match gate.release.recv_timeout(DEADLINE) {
                    Err(mpsc::RecvTimeoutError::Disconnected) => return Err(Io),
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        panic!("controller did not release publisher")
                    }
                    Ok(()) => {}
                }
            }
            Ok(())
        })
    }
}
pub(crate) fn counts(s: &impl Store) -> (usize, usize) {
    let e = s.events();
    (
        e.staged.load(Ordering::Relaxed),
        e.switched.load(Ordering::Relaxed),
    )
}
type Change = Box<dyn FnOnce(&mut Proof)>;
thread_local! {pub(super) static CHANGE:std::cell::RefCell<Option<Change>>=const{std::cell::RefCell::new(None)};}

pub(crate) use super::Image;
use std::{fmt, sync::mpsc, time::Duration};
const DEADLINE: Duration = Duration::from_secs(30);
struct Gate {
    expected: Phase,
    reached: mpsc::Sender<(Id, Phase)>,
    release: mpsc::Receiver<()>,
}
thread_local! {static GATE:std::cell::RefCell<Option<Gate>>=const{std::cell::RefCell::new(None)};}

impl Image {
    pub fn manifest(&self) -> &[u8] {
        &self.files.manifest
    }
    pub fn files(&self) -> &[Vec<u8>] {
        &self.files.blobs
    }
    pub fn parent(&self) -> Option<Hash> {
        self.parent
    }
}
impl PartialEq for Image {
    fn eq(&self, other: &Self) -> bool {
        self.parent() == other.parent()
            && self.manifest() == other.manifest()
            && self.files() == other.files()
    }
}
impl Eq for Image {}
impl fmt::Debug for Image {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Image(..)")
    }
}
pub(crate) fn candidate(plan: &Plan<'_, impl Store>) -> Image {
    plan.image.clone()
}
pub(crate) fn image(s: &impl Store) -> Result<Option<Image>> {
    Ok(s.select()?.map(|c| c.image))
}
pub(crate) fn parent_key(git: &crate::local_git::trial::Git) -> Hash {
    git.parent_key()
}
pub(crate) fn substitute(s: &snapshot::Snapshot, image: &Image) {
    s.substitute(image)
}
pub(crate) fn open_candidate(
    plan: &Plan<'_, impl Store>,
    password: String,
    schema: DbSchema,
    limits: Limits,
) -> Result<Database> {
    let password = Zeroizing::new(password);
    let head = &plan.receipt.checked()?.evidence.target;
    preflight(plan.store, head, &password, &schema, limits)?;
    let current = Current {
        condition: head.condition,
        image: candidate(plan),
        repository: serialization::hex(head.identity.vault),
    };
    let verified = client::authenticate(
        head.identity.vault,
        password,
        schema,
        limits,
        current.source(),
        Some(&head.identity.slot),
    )?;
    current.compare(head)?;
    Ok(verified.into_open().0)
}

// A dropped sender also aborts the publisher during controller unwinding.
// The scoped join proves termination independently of the visible package.
pub(crate) fn interrupt<S: Store>(plan: Plan<'_, S>, phase: Phase) -> (Phase, usize) {
    paused(plan, phase, false, || {})
}
pub(super) fn finish_under_contention<S: Store>(plan: Plan<'_, S>, inspect: impl FnOnce()) {
    assert_eq!(
        paused(plan, Phase::Before, true, inspect),
        (Phase::Before, 1)
    );
}
fn paused<S: Store>(
    plan: Plan<'_, S>,
    phase: Phase,
    finish: bool,
    inspect: impl FnOnce(),
) -> (Phase, usize) {
    let target = plan.receipt().target();
    let frozen = candidate(&plan);
    let s = plan.store;
    let operation = plan.receipt.retained.evidence.operation;
    let expected = if phase == Phase::After {
        Some(candidate(&plan))
    } else {
        image(s).unwrap()
    };
    std::thread::scope(|scope| {
        let (release, wait) = mpsc::channel();
        let (entered, events) = mpsc::channel();
        let worker = scope.spawn(move || {
            GATE.set(Some(Gate {
                expected: phase,
                reached: entered,
                release: wait,
            }));
            plan.publish()
        });
        let (actual, observed) = events
            .recv_timeout(DEADLINE)
            .expect("missing publication event");
        assert!(operation == actual && observed == phase);
        match image(s) {
            Ok(current) => assert_eq!(current, expected),
            Err(Busy) => {}
            Err(e) => panic!("racing read failed: {e:?}"),
        }
        inspect();
        if finish {
            release.send(()).unwrap();
        }
        drop(release);
        let result = worker.join().expect("publisher panic");
        if finish {
            assert!(matches!(result,Ok(h) if h==target));
        } else {
            match phase {
                Phase::First | Phase::Before => {
                    assert!(matches!(result, Err(PublishError::Rejected(Io))))
                }
                Phase::After => assert!(matches!(result, Err(PublishError::Unknown))),
            }
        }
        let count = 1 + events.try_iter().count();
        assert_eq!(
            image(s).unwrap(),
            if finish { Some(frozen) } else { expected }
        );
        (observed, count)
    })
}
