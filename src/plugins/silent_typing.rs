//! Silent typing: Phoenix reports "is typing" with
//! `POST /channels/{id}/typing`. The proxy answers 204 itself without
//! forwarding anything to Discord, so nobody sees the indicator.

use tracing::debug;

use crate::state::App;

pub fn should_block(app: &App, channel_id: u64) -> bool {
    if !crate::settings::scopes::config_here(app, Some(channel_id), None).silent_typing.enabled {
        return false;
    }
    debug!("silent typing: typing indicator blocked (channel {channel_id})");
    app.health.acted("silent-typing");
    true
}
