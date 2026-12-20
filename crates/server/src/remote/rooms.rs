//! Rooms, in memory only (`RemoteRooms.cs`, ADR 20261018-63 §1). Nothing here needs to survive a
//! restart: the player republishes its full state when it reconnects.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tgd_core::remote::{DeviceHello, DeviceInfo, PlayerSnapshot, RoomState};

/// Tabs per room. A bound, not a feature.
pub const MAX_MEMBERS: usize = 20;

#[derive(Default)]
pub struct RemoteRooms {
    rooms: Mutex<HashMap<String, Arc<Room>>>,
}

impl RemoteRooms {
    pub fn room(&self, user_key: &str) -> Arc<Room> {
        self.lock().entry(user_key.to_owned()).or_default().clone()
    }

    pub fn drop_if_empty(&self, user_key: &str) {
        let mut rooms = self.lock();
        if rooms.get(user_key).is_some_and(|r| r.is_empty()) {
            rooms.remove(user_key);
        }
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, Arc<Room>>> {
        self.rooms.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

struct Member {
    connection_id: String,
    hello: DeviceHello,
    last: Option<PlayerSnapshot>,
    published_at: u64,
}

#[derive(Default)]
struct Inner {
    /// In join order, as the C# dictionary enumerated them.
    members: Vec<Member>,
    active: Option<String>,
    order: u64,
}

impl Inner {
    fn member(&self, id: &str) -> Option<&Member> {
        self.members.iter().find(|m| m.connection_id == id)
    }

    fn is_playing(&self, id: &str) -> bool {
        self.member(id)
            .and_then(|m| m.last.as_ref())
            .is_some_and(PlayerSnapshot::is_playing)
    }

    /// A playing tab first, then the most recent one with something loaded.
    fn next_active(&self) -> Option<String> {
        self.members
            .iter()
            .filter(|m| m.last.as_ref().is_some_and(|s| s.track.is_some()))
            .max_by(|a, b| {
                let playing = |m: &Member| m.last.as_ref().is_some_and(PlayerSnapshot::is_playing);
                playing(a)
                    .cmp(&playing(b))
                    .then(a.published_at.cmp(&b.published_at))
            })
            .map(|m| m.connection_id.clone())
    }
}

#[derive(Default)]
pub struct Room {
    inner: Mutex<Inner>,
}

impl Room {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.lock().members.is_empty()
    }

    #[must_use]
    pub fn active_connection_id(&self) -> Option<String> {
        self.lock().active.clone()
    }

    /// `false` when the room is full.
    pub fn join(&self, connection_id: &str, hello: DeviceHello) -> bool {
        let mut inner = self.lock();
        if let Some(m) = inner
            .members
            .iter_mut()
            .find(|m| m.connection_id == connection_id)
        {
            *m = Member {
                connection_id: connection_id.to_owned(),
                hello,
                last: None,
                published_at: 0,
            };
            return true;
        }
        if inner.members.len() >= MAX_MEMBERS {
            return false;
        }
        inner.members.push(Member {
            connection_id: connection_id.to_owned(),
            hello,
            last: None,
            published_at: 0,
        });
        true
    }

    /// Removes a tab. `true` when the active player changed.
    pub fn leave(&self, connection_id: &str) -> bool {
        let mut inner = self.lock();
        inner.members.retain(|m| m.connection_id != connection_id);
        if inner.active.as_deref() != Some(connection_id) {
            return false;
        }
        inner.active = inner.next_active();
        true
    }

    #[must_use]
    pub fn hello_of(&self, connection_id: &str) -> Option<DeviceHello> {
        self.lock().member(connection_id).map(|m| m.hello.clone())
    }

    /// Records a snapshot. A tab that starts playing takes the active role (last press wins); the
    /// second value is the tab it took it from, which is told to pause. A paused tab becomes active
    /// only if nobody is. A tab that unloads gives the role to whoever is next.
    /// Returns whether the active player changed.
    pub fn publish(&self, connection_id: &str, snapshot: PlayerSnapshot) -> (bool, Option<String>) {
        let mut inner = self.lock();
        let before = inner.active.clone();
        inner.order += 1;
        let order = inner.order;
        let loaded = snapshot.track.is_some();
        let playing = snapshot.is_playing();
        let Some(index) = inner
            .members
            .iter()
            .position(|m| m.connection_id == connection_id)
        else {
            return (false, None);
        };
        inner.members[index].last = Some(snapshot);
        inner.members[index].published_at = order;

        let mut superseded = None;
        if !loaded {
            inner.members[index].last = None;
            if inner.active.as_deref() == Some(connection_id) {
                inner.active = inner.next_active();
            }
        } else if playing && inner.active.as_deref() != Some(connection_id) {
            if let Some(previous) = inner.active.clone()
                && inner.is_playing(&previous)
            {
                superseded = Some(previous);
            }
            inner.active = Some(connection_id.to_owned());
        } else if inner.active.is_none() {
            inner.active = Some(connection_id.to_owned());
        }
        (before != inner.active, superseded)
    }

    #[must_use]
    pub fn state(&self) -> RoomState {
        let inner = self.lock();
        let devices = inner
            .members
            .iter()
            .map(|m| DeviceInfo {
                connection_id: m.connection_id.clone(),
                device_id: m.hello.device_id.clone(),
                name: m.hello.name.clone(),
                is_active: inner.active.as_deref() == Some(m.connection_id.as_str()),
            })
            .collect();
        let snapshot = inner
            .active
            .as_deref()
            .and_then(|id| inner.member(id))
            .and_then(|m| m.last.clone());
        RoomState {
            devices,
            active_connection_id: inner.active.clone(),
            snapshot,
            connection_id: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use tgd_core::remote::RemoteTrack;

    use super::*;

    fn hello(name: &str) -> DeviceHello {
        DeviceHello {
            device_id: format!("dev-{name}"),
            tab_id: "tab".into(),
            name: name.into(),
        }
    }

    fn snap(state: &str, loaded: bool) -> PlayerSnapshot {
        PlayerSnapshot {
            v: 1,
            state: state.into(),
            track: loaded.then(|| RemoteTrack {
                file_id: "f".into(),
                ..RemoteTrack::default()
            }),
            ..PlayerSnapshot::default()
        }
    }

    #[test]
    fn last_press_wins_and_the_previous_player_is_superseded() {
        let room = Room::default();
        room.join("a", hello("a"));
        room.join("b", hello("b"));
        assert_eq!(room.publish("a", snap("Playing", true)), (true, None));
        assert_eq!(
            room.publish("b", snap("Playing", true)),
            (true, Some("a".into()))
        );
        assert_eq!(room.active_connection_id().as_deref(), Some("b"));
    }

    #[test]
    fn a_paused_tab_becomes_active_only_if_nobody_is() {
        let room = Room::default();
        room.join("a", hello("a"));
        room.join("b", hello("b"));
        assert_eq!(room.publish("a", snap("Paused", true)), (true, None));
        assert_eq!(room.publish("b", snap("Paused", true)), (false, None));
        assert_eq!(room.active_connection_id().as_deref(), Some("a"));
    }

    #[test]
    fn leaving_hands_the_role_to_a_playing_tab_first() {
        let room = Room::default();
        room.join("a", hello("a"));
        room.join("b", hello("b"));
        room.join("c", hello("c"));
        room.publish("b", snap("Playing", true));
        room.publish("c", snap("Paused", true));
        room.publish("a", snap("Playing", true));
        assert!(room.leave("a"));
        assert_eq!(room.active_connection_id().as_deref(), Some("b"));
        assert_eq!(room.state().devices.len(), 2);
    }

    #[test]
    fn the_room_is_bounded() {
        let room = Room::default();
        for i in 0..MAX_MEMBERS {
            assert!(room.join(&i.to_string(), hello("x")));
        }
        assert!(!room.join("one-too-many", hello("x")));
    }
}
