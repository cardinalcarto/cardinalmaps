//! The providers this fetcher knows, and which of them are enabled.
//!
//! A provider is enabled by its credential being in the environment.
//! Adding a provider is its module in `valinor-live-traffic`, and one line in [`REGISTRY`].

use valinor_live_traffic::Provider;
use valinor_live_traffic::providers::odot::Odot;
use valinor_live_traffic::providers::wsdot::Wsdot;

/// One known provider.
pub struct Entry {
    /// The environment variable that holds the provider's credential, and so enables it.
    pub credential: &'static str,
    /// Makes the provider from its credential.
    pub build: fn(String) -> Box<dyn Provider>,
}

/// Every known provider.
pub const REGISTRY: &[Entry] = &[
    Entry {
        credential: "WSDOT_ACCESS_CODE",
        build: |code| Box::new(Wsdot::new(code)),
    },
    Entry {
        credential: "ODOT_SUBSCRIPTION_KEY",
        build: |key| Box::new(Odot::new(key)),
    },
];

/// The providers whose credentials `variable` gives, in the registry's order.
///
/// A credential that is blank counts as absent. Surrounding whitespace is removed:
/// a secret pasted with a trailing newline is a common way to get every request refused.
pub fn enabled(variable: impl Fn(&str) -> Option<String>) -> Vec<Box<dyn Provider>> {
    REGISTRY
        .iter()
        .filter_map(|entry| {
            let credential = variable(entry.credential)?;
            let credential = credential.trim();
            (!credential.is_empty()).then(|| (entry.build)(credential.to_owned()))
        })
        .collect()
}

/// The registry's credential variables, for the message when none is set.
pub fn credentials() -> String {
    REGISTRY
        .iter()
        .map(|entry| entry.credential)
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(variables: &[(&str, &str)]) -> Vec<&'static str> {
        enabled(|name| {
            variables
                .iter()
                .find(|(variable, _)| *variable == name)
                .map(|(_, value)| (*value).to_owned())
        })
        .iter()
        .map(|provider| provider.name())
        .collect()
    }

    #[test]
    fn providers_are_enabled_by_their_credentials() {
        assert!(names(&[]).is_empty());
        assert_eq!(names(&[("WSDOT_ACCESS_CODE", "code")]), vec!["wsdot"]);
        assert_eq!(names(&[("ODOT_SUBSCRIPTION_KEY", "key")]), vec!["odot"]);
        assert_eq!(
            names(&[
                ("ODOT_SUBSCRIPTION_KEY", "key"),
                ("WSDOT_ACCESS_CODE", "code")
            ]),
            vec!["wsdot", "odot"]
        );
        assert!(names(&[("WSDOT_ACCESS_CODE", "  \n")]).is_empty());
        assert!(names(&[("UNRELATED", "x")]).is_empty());
    }

    #[test]
    fn credentials_are_trimmed() {
        let providers = enabled(|name| (name == "WSDOT_ACCESS_CODE").then(|| " code\n".to_owned()));
        let request = providers[0].request("flow", "data").expect("a request");
        assert!(request.url.ends_with("?AccessCode=code"));
    }

    #[test]
    fn provider_names_and_credentials_are_distinct() {
        let providers = enabled(|_| Some("x".to_owned()));
        assert_eq!(providers.len(), REGISTRY.len());
        let mut names: Vec<_> = providers.iter().map(|provider| provider.name()).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), REGISTRY.len());
        assert_eq!(credentials(), "WSDOT_ACCESS_CODE, ODOT_SUBSCRIPTION_KEY");
    }
}
