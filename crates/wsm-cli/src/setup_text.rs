//! Setup state and logs store the original English lines, including values. Match
//! only Orchard's persisted templates at display time, so a resumed install can
//! switch languages and old records remain usable. Leave unknown details alone.
use std::fmt::Display;
use wsm_core::setup_state::SetupState;
use wsm_integration::apple_installer::DamagedInstaller;

use crate::i18n;

pub(crate) const MESSAGES: &[&str] = &[
    "the drive holding the macOS disk is almost full ({} MiB free); free some space and run `wsm install-os` again",
    "waiting for Recovery to start",
    "macOS Recovery did not finish starting within 10 minutes",
    "opening Terminal in Recovery",
    "could not open Terminal in macOS Recovery",
    "erasing the {} GiB disk as Macintosh HD",
    "the disk could not be prepared ({})",
    "checking Macintosh HD",
    "Macintosh HD is not mounted and writable ({})",
    "running Apple's installer (licence accepted in wsm install-os)",
    "typing into Recovery kept arriving garbled",
    "this Recovery has no command-line installer (startosinstall)",
    "startosinstall refused to install (see the log on the saved screen)",
    "copying Apple's installer ({} GiB) from the host",
    "checking Apple's installer for damage",
    "Apple's installer in Orchard's cache was damaged and has been deleted ({}). The next try downloads a new one",
    "Apple's installer {} is damaged, but it could not be deleted ({}). Delete it by hand, so that the next try downloads a new one",
    "Apple's installer in Orchard's cache is damaged ({}). Recovery downloads macOS instead, and the next install gets a new copy",
    "your own installer {} is damaged. Orchard has not changed it. Get a new copy, or leave out --installer to let Orchard download one",
    "{}, and the installer window could not be opened. Run `wsm install-os --manual` to install by hand",
    "starting the installed disk's Recovery (attempt {})",
    "could not start the installed disk's Recovery (Cmd+R) with the setup stick",
    "creating the account, skipping Setup Assistant, installing orchard-agent",
    "the first-boot setup script failed ({})",
    "macOS did not finish installing within {} hours",
    "the VM kept powering off during the install",
    "macOS kept restarting into Recovery instead of installing",
    "{} min, disk {} GiB; macOS downloads, then restarts several times",
    "the macOS installer reported an error",
    "{} min; macOS is finishing its first start",
    "the VM kept powering off during its first start",
    "macOS answered but the desktop of '{}' did not come up (console user: {})",
    "signing in",
    "macOS started, but orchard-agent never answered",
    "macOS did not reach a steady desktop",
    "waiting for the macOS desktop ({} min)",
    "signing in ({} min), orchard-agent online, expected session={}, Finder={}, Setup Assistant={}",
    "waiting for the macOS desktop ({} min), awaiting orchard-agent",
];

/// What to say about a damaged installer after `discarded`, the attempt to delete it. A file of the
/// user's own is never deleted.
pub(crate) fn damaged_installer(d: &DamagedInstaller, discarded: anyhow::Result<()>) -> String {
    let path = d.path().display();
    match discarded {
        _ if !d.is_own() => format!(
            "your own installer {path} is damaged. Orchard has not changed it. Get a new copy, or leave out --installer to let Orchard download one"
        ),
        Ok(()) => format!(
            "Apple's installer in Orchard's cache was damaged and has been deleted ({path}). The next try downloads a new one"
        ),
        Err(e) => format!(
            "Apple's installer {path} is damaged, but it could not be deleted ({e:#}). Delete it by hand, so that the next try downloads a new one"
        ),
    }
}

pub(crate) fn progress(state: &SetupState, now: u64) -> String {
    state.progress_line_with_detail(now, &display(&state.detail))
}

pub(crate) fn display(raw: &str) -> String {
    if i18n::language() == "en" || raw.is_empty() {
        return raw.to_owned();
    }
    localize(raw, i18n::translate)
}

// Only match an entire line. No templates have adjacent fields, so all
// arguments are separated by nonempty delimiters.
fn arguments<'a>(raw: &'a str, template: &str) -> Option<Vec<&'a str>> {
    let mut parts = template.split("{}");
    let mut tail = raw.strip_prefix(parts.next()?)?;
    let mut values = Vec::new();
    let mut parts = parts.peekable();
    while let Some(delimiter) = parts.next() {
        if parts.peek().is_none() {
            values.push(tail.strip_suffix(delimiter)?);
            tail = "";
        } else {
            let (value, next) = tail.split_once(delimiter)?;
            values.push(value);
            tail = next;
        }
    }
    tail.is_empty().then_some(values)
}

fn localize(raw: &str, translate: fn(&str) -> &str) -> String {
    for &template in MESSAGES {
        let Some(mut values) = arguments(raw, template) else { continue };
        if template.starts_with("signing in (") {
            for value in values.iter_mut().skip(1) {
                *value = match *value {
                    "true" => translate("yes"),
                    "false" => translate("no"),
                    _ => return raw.to_owned(),
                };
            }
        } else if template.starts_with("{}, and the installer") {
            values[0] = translate(values[0]);
        }
        let text = translate(template);
        if text.matches("{}").count() != values.len() {
            break;
        }
        let params: Vec<_> = values.iter().map(|v| v as &dyn Display).collect();
        return wsm_core::locale::render(text, &params);
    }
    raw.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn translate(s: &str) -> &str {
        match s {
            "signing in ({} min), orchard-agent online, expected session={}, Finder={}, Setup Assistant={}" =>
                "Anmeldung ({} min), orchard-agent online, Sitzung={}, Finder={}, Assistent={}",
            "yes" => "ja",
            "no" => "nein",
            "waiting for the macOS desktop ({} min)" => "Warten auf den Schreibtisch ({} min)",
            _ => s,
        }
    }

    #[test]
    fn saved_details_render_in_the_current_language() {
        let original = "signing in (3 min), orchard-agent online, expected session=true, Finder=true, Setup Assistant=false";
        assert_eq!(localize(original, translate), "Anmeldung (3 min), orchard-agent online, Sitzung=ja, Finder=ja, Assistent=nein");
        assert_eq!(localize("waiting for the macOS desktop (4 min)", translate), "Warten auf den Schreibtisch (4 min)");
        for unknown in ["private {} detail", "waiting for the macOS desktop (4 min) extra"] {
            assert_eq!(localize(unknown, translate), unknown);
        }
    }

    #[test]
    fn legacy_templates_round_trip_without_interpreting_values() {
        for &template in MESSAGES {
            let text = template.replace("{}", "test{}");
            let args = arguments(&text, template).unwrap();
            assert_eq!(args.len(), template.matches("{}").count());
            assert!(args.iter().all(|v| *v == "test{}"));
        }
    }
}
