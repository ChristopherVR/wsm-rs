//! Re-export of the shared `orchard-agent` client (lives in `wsm-integration` so the daemon
//! can use it too).

pub use wsm_integration::agent::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Probe {
    Agent,
    Window,
}

/// Metadata from the first successful, authenticated ping, valid for this launch only.
pub(crate) struct ReadyGuest {
    pub agent: AgentClient,
    pub macos: Option<String>,
    pub sign_in_browser: bool,
    display_awake: bool,
}

impl ReadyGuest {
    pub async fn probe(agent: &AgentClient, purpose: Probe) -> Option<Self> {
        let agent = agent.clone();
        tokio::task::spawn_blocking(move || {
            let mut request = serde_json::json!({ "cmd": "ping" });
            if purpose == Probe::Window {
                request["check_display"] = true.into();
            }
            let reply = agent.request(request).ok()?;
            (reply["ok"] == true).then(|| Self {
                agent,
                macos: reply["macos"].as_str().map(str::to_owned),
                sign_in_browser: reply["sign_in_browser"] == true,
                display_awake: reply["display_awake"] == true,
            })
        })
        .await
        .ok()?
    }

    pub async fn wake_display_if_needed(self) -> anyhow::Result<()> {
        // An old agent omits display_awake. Keep the existing best-effort wake for
        // sleeping displays and for any reply that does not confirm an active display.
        if !self.display_awake {
            tokio::task::spawn_blocking(move || {
                let _ = self.agent.exec_argv(
                    "caffeinate",
                    &["-u".into(), "-t".into(), "1".into()],
                    std::time::Duration::from_secs(5),
                );
            })
            .await?;
        }
        Ok(())
    }
}
