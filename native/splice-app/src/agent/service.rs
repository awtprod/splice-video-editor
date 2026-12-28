//! Which model the assistant talks to, and what the user has said about it: the service, its
//! model, its address, and whether it may be sent pictures. Kept with the preferences; the key
//! is not (`keys`).

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Deserializer, Serialize};

use super::http::Address;
use super::wire::Form;

/// Who runs the model.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Service {
    #[default]
    Claude,
    OpenAi,
    Gemini,
    /// Models on this computer.
    Ollama,
    /// Anything that speaks OpenAI's chat completions.
    Other,
}

impl Service {
    pub const ALL: [Service; 5] = [Service::Claude, Service::OpenAi, Service::Gemini, Service::Ollama, Service::Other];

    pub fn name(self) -> &'static str {
        match self {
            Service::Claude => "Claude (Anthropic)",
            Service::OpenAi => "OpenAI",
            Service::Gemini => "Gemini (Google)",
            Service::Ollama => "Ollama (on this computer)",
            Service::Other => "Another service",
        }
    }

    pub fn form(self) -> Form {
        if self == Service::Claude { Form::Messages } else { Form::Completions }
    }

    /// Where it is, unless the user says otherwise.
    pub fn address(self) -> &'static str {
        match self {
            Service::Claude => "https://api.anthropic.com",
            Service::OpenAi => "https://api.openai.com/v1",
            Service::Gemini => "https://generativelanguage.googleapis.com/v1beta/openai",
            Service::Ollama => "http://localhost:11434/v1",
            Service::Other => "",
        }
    }

    /// The model used until the user picks one.
    fn model(self) -> &'static str {
        if self == Service::Claude { "claude-opus-5-6" } else { "" }
    }

    /// Whether it answers nobody without a key.
    pub fn needs_key(self) -> bool {
        matches!(self, Service::Claude | Service::OpenAi | Service::Gemini)
    }

    /// Where its keys are made.
    pub fn key_page(self) -> Option<&'static str> {
        match self {
            Service::Claude => Some("https://platform.claude.com/settings/keys"),
            Service::OpenAi => Some("https://platform.openai.com/api-keys"),
            Service::Gemini => Some("https://aistudio.google.com/apikey"),
            Service::Ollama | Service::Other => None,
        }
    }

    /// The environment variable its other programs read the key from.
    fn variable(self) -> Option<&'static str> {
        match self {
            Service::Claude => Some("ANTHROPIC_API_KEY"),
            Service::OpenAi => Some("OPENAI_API_KEY"),
            Service::Gemini => Some("GEMINI_API_KEY"),
            Service::Ollama | Service::Other => None,
        }
    }
}

/// The environment variable with the key for an address: only a service's own has one, so that
/// a key set for it goes nowhere else.
pub fn variable(origin: &str) -> Option<&'static str> {
    let own = |s: &Service| Address::parse(s.address()).is_ok_and(|a| a.origin == origin);
    Service::ALL.into_iter().find(own).and_then(Service::variable)
}

/// What the preferences keep.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    pub service: Service,
    /// The model picked for each service, and the address where it is not the usual one.
    models: BTreeMap<Service, String>,
    addresses: BTreeMap<Service, String>,
    /// The addresses (their origins) that may be sent pictures.
    pictures: BTreeSet<String>,
    /// Changes are made without asking first. (Files are always asked about.)
    pub at_once: bool,
    /// No chat is kept on this computer ([`super::shelf`]).
    pub keep_none: bool,
    /// Other programs on this computer may work in the open project ([`crate::mcp`]), and may
    /// be shown pictures.
    pub outside: bool,
    pub outside_pictures: bool,
}

impl Settings {
    pub fn model(&self) -> &str {
        self.models.get(&self.service).map_or(self.service.model(), String::as_str)
    }

    pub fn set_model(&mut self, model: &str) {
        self.models.insert(self.service, model.trim().into());
    }

    pub fn address(&self) -> &str {
        self.addresses.get(&self.service).map_or(self.service.address(), String::as_str)
    }

    /// Another address for the service; nothing for its usual one.
    pub fn set_address(&mut self, address: &str) {
        let address = address.trim();
        if address.is_empty() || address == self.service.address() {
            self.addresses.remove(&self.service);
        } else {
            self.addresses.insert(self.service, address.into());
        }
    }

    pub fn at(&self) -> Result<Address, String> {
        Address::parse(self.address())
    }

    /// Whether what is said costs what Anthropic asks for it.
    pub fn is_anthropic(&self) -> bool {
        self.service == Service::Claude && self.address() == Service::Claude.address()
    }

    pub fn may_see(&self) -> bool {
        self.at().is_ok_and(|a| self.pictures.contains(&a.origin))
    }

    pub fn let_see(&mut self, on: bool) {
        let Ok(a) = self.at() else { return };
        if on {
            self.pictures.insert(a.origin);
        } else {
            self.pictures.remove(&a.origin);
        }
    }
}

/// The settings in a preferences file; the usual ones when they cannot be read (which must not
/// cost the user the other preferences).
pub fn read<'de, D: Deserializer<'de>>(d: D) -> Result<Settings, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    Ok(serde_json::from_value(v).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_from_the_environment_is_for_its_own_service_only() {
        assert_eq!(variable("https://api.anthropic.com:443"), Some("ANTHROPIC_API_KEY"));
        assert_eq!(variable("https://api.openai.com:443"), Some("OPENAI_API_KEY"));
        for other in ["https://example.com:443", "http://api.openai.com:80", "http://localhost:11434"] {
            assert_eq!(variable(other), None, "{other}");
        }
    }

    #[test]
    fn leave_to_see_pictures_is_for_one_address() {
        let mut s = Settings::default();
        assert!(!s.may_see());
        s.let_see(true);
        assert!(s.may_see());
        s.set_address("https://example.com/v1");
        assert!(!s.may_see(), "another address was not asked about");
        s.set_address("");
        assert!(s.may_see());
        s.service = Service::OpenAi;
        assert!(!s.may_see());
    }

    #[test]
    fn unreadable_settings_leave_the_other_preferences() {
        let text = r#"{ "ripple": true, "assistant": { "service": "from the future" } }"#;
        let p: crate::prefs::Prefs = serde_json::from_str(text).expect("read");
        assert!(p.ripple);
        assert_eq!(p.assistant, Settings::default());
        let mut p = crate::prefs::Prefs::default();
        p.assistant.service = Service::Ollama;
        p.assistant.set_model("llama");
        let text = serde_json::to_string(&p).expect("written");
        assert_eq!(serde_json::from_str::<crate::prefs::Prefs>(&text).expect("read"), p);
    }
}
