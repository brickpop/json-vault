use super::*;
use crate::switch::Switch;

pub(super) fn check_switch<S: Store + 'static>(store: S) {
    let store = Switch::new(store);
    let a = seed(&store);
    let mut writer = client();
    let mut s = open(&store, &mut writer, &a);
    edit(&mut s, Moved);
    let (id, b) = prepare(&mut s, Moved);
    s.publish_once(id.clone()).unwrap();
    settle(&mut s, &store, &id, &b, Moved, Moved);

    edit(&mut s, Restocked);
    let before = revisions(&s);
    let result = s.prepare_store_save(s.view().revision(), |collection, key| {
        store.redirect();
        approve_live(Restocked, collection, key)
    });
    store.restore();
    assert!(matches!(result, Err(Storage(ClientError::Binding))));
    state(&s, &b, Moved, Restocked, Idle, Some(&id));
    assert!(before == revisions(&s));
    assert!(matches!(s.resolve(id.clone()), Ok(Confirmed)));
    state(&s, &b, Moved, Restocked, Idle, Some(&id));
    assert!(before == revisions(&s));
    reopen(&store, &b, Moved);

    let (next, target) = prepare(&mut s, Restocked);
    assert!(next != id);
    s.publish_once(next.clone()).unwrap();
    settle(&mut s, &store, &next, &target, Restocked, Restocked);
}
