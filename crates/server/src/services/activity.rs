// SPDX-License-Identifier: MIT
//! The games an account plays, for the account itself and its friends. Nothing shows this to players yet; a page or
//! an operation for it must ask here, so that one place decides who may see it.

use crate::Result;
use crate::core::store::{Record, Relation, Store};
use crate::services::hub::Hub;

/// A title an account plays.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Played {
    pub record: Record,
    pub connected: bool,
}

/// Whether `viewer` may see what `account` plays: itself and its friends, nobody else. A player's wish to hide it
/// would be asked for here, too.
fn may_see(store: &Store, viewer: i64, account: i64) -> Result<bool> {
    Ok(viewer == account
        || store.friend_list(viewer)?.iter().any(|(id, _, relation)| *id == account && *relation == Relation::Friend))
}

fn played(store: &Store, hub: &Hub, viewer: i64, account: i64) -> Result<Vec<Played>> {
    let records = store.played(account)?.into_iter();
    // To others a player who appears offline is not connected.
    let connected = |title: &str| hub.connected(title, account, viewer == account);
    Ok(records.map(|record| Played { connected: connected(&record.title), record }).collect())
}

/// What `account` plays, or `None` when that is no business of `viewer`.
pub fn of(store: &Store, hub: &Hub, viewer: i64, account: i64) -> Result<Option<Vec<Played>>> {
    if may_see(store, viewer, account)? { played(store, hub, viewer, account).map(Some) } else { Ok(None) }
}

/// What the friends of `viewer` play, by their account numbers.
pub fn of_friends(store: &Store, hub: &Hub, viewer: i64) -> Result<Vec<(i64, Vec<Played>)>> {
    let mut friends = Vec::new();
    for (id, _, _) in store.friend_list(viewer)? {
        if let Some(games) = of(store, hub, viewer, id)? {
            friends.push((id, games));
        }
    }
    Ok(friends)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::core::password::{Letters, Verifier, scheme};
    use crate::core::store::test_store;
    use crate::services::hub::tests::{hub, player};
    use crate::services::hub::{PlayTime, PlayTimes, Told};

    #[test]
    fn an_account_and_its_friends_see_what_it_plays() {
        let mut store = test_store();
        let hub = hub();
        let verifier = Verifier::new(b"x", scheme(1)).unwrap();
        let add = |nick: &str| store.create("fsw", nick, &verifier, Letters::AnyCase).unwrap().unwrap();
        let [own, friend, asked, stranger] = ["Own", "Friend", "Asked", "Stranger"].map(add);
        store.request_friend(own, friend).unwrap();
        store.accept_friend(friend, own).unwrap();
        store.request_friend(own, asked).unwrap();
        store.add_played(&PlayTimes::from([((own, "one".into()), PlayTime::now(60))])).unwrap();
        let connection = player(&hub, "one", "Own", own);

        for viewer in [own, friend] {
            let seen = of(&store, &hub, viewer, own).unwrap().unwrap();
            assert_eq!((seen.len(), seen[0].record.seconds, seen[0].connected), (1, 60, true));
        }
        for viewer in [asked, stranger, 0, 99] {
            assert_eq!(of(&store, &hub, viewer, own).unwrap(), None, "{viewer}");
        }
        assert_eq!(of_friends(&store, &hub, friend).unwrap().len(), 1);
        assert_eq!(of_friends(&store, &hub, own).unwrap(), [(friend, Vec::new())]);
        assert_eq!(of_friends(&store, &hub, stranger).unwrap(), []);

        // Who appears offline does so here, too, but not to themselves.
        hub.tell(connection, Told { mission: false, crc: 0, voice: false, visible: false });
        assert!(!of(&store, &hub, friend, own).unwrap().unwrap()[0].connected);
        assert!(of(&store, &hub, own, own).unwrap().unwrap()[0].connected);
    }
}
