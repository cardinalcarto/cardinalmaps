//! Keep keys, MLS state and Loro history on the native side. The app only
//! transports opaque signed requests and receives filtered views. Never pass
//! a parser or library error (which can include user text) through the bridge.
use flutter_rust_bridge::frb;
use shared_maps::{ActionLimit, ActionOptions, Client, Request};
use std::path::Path;
use zeroize::Zeroizing;

#[frb(opaque)]
pub struct NativeMaps {
    inner: Client,
}

pub enum MapActionError {
    Invalid,
    GrantAdmin,
    Places,
}

pub struct Outgoing {
    pub path: String,
    pub bytes: Vec<u8>,
}

impl From<Request> for Outgoing {
    fn from(req: Request) -> Self {
        Self {
            path: req.path,
            bytes: req.bytes,
        }
    }
}

impl NativeMaps {
    pub fn open(path: String, seed: Vec<u8>) -> Result<Self, String> {
        let seed = Zeroizing::new(seed);
        Client::open(Path::new(&path), &seed)
            .map(|inner| Self { inner })
            .map_err(|_| "Could not open shared maps".into())
    }

    pub fn installation(&self) -> String {
        self.inner.installation().to_owned()
    }

    pub fn profile(&self) -> Result<(String, bool), String> {
        self.inner
            .profile()
            .map_err(|_| "Cannot read profile".into())
    }

    pub fn save_profile(&mut self, name: String, accepted: bool) -> Result<(), String> {
        self.inner
            .save_profile(&name, accepted)
            .map_err(|_| "Cannot save profile".into())
    }

    pub fn set_blocked(&mut self, ids: Vec<String>) -> Result<(), String> {
        self.inner
            .set_blocked(ids)
            .map_err(|_| "Cannot update blocked people".into())
    }

    pub fn act(
        &mut self,
        map: String,
        action: String,
        free_place_limit: Option<u32>,
        local_only: bool,
    ) -> Result<String, MapActionError> {
        let action = serde_json::from_str(&action).map_err(|_| MapActionError::Invalid)?;
        let options = ActionOptions {
            free_place_limit: free_place_limit.map(|n| n as usize),
            local_only,
        };
        self.inner
            .act_with_options(&map, action, options)
            .map_err(|e| match e.downcast_ref() {
                Some(ActionLimit::GrantAdmin) => MapActionError::GrantAdmin,
                Some(ActionLimit::Places) => MapActionError::Places,
                None => MapActionError::Invalid,
            })
    }

    /// JSON map of changed IDs to filtered views, or null for forgotten maps.
    pub fn take_updates(&mut self) -> Result<String, String> {
        let changes = self
            .inner
            .take_updates()
            .map_err(|_| "Cannot read shared maps")?;
        serde_json::to_string(&changes).map_err(|_| "Cannot display shared maps".into())
    }

    pub fn preview(&self, fragment: String) -> Result<String, String> {
        self.inner
            .preview(&fragment)
            .map(|v| v.to_string())
            .map_err(|_| "Invalid link".into())
    }

    pub fn fragment(&self, map: String, invite: String) -> Result<String, String> {
        self.inner
            .fragment(&map, &invite)
            .map_err(|_| "Link unavailable".into())
    }

    pub fn begin(&mut self, map: String) -> Result<Option<Outgoing>, String> {
        self.inner
            .begin(&map)
            .map(|o| o.map(Into::into))
            .map_err(|_| "Cannot sync map".into())
    }

    pub fn receive(
        &mut self,
        map: String,
        status: u16,
        bytes: Vec<u8>,
    ) -> Result<Option<Outgoing>, String> {
        self.inner
            .receive(&map, status, &bytes)
            .map(|o| o.map(Into::into))
            .map_err(|_| "Cannot sync map".into())
    }
}
