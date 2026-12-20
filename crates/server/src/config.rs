//! Configuration the way ASP.NET read it: keys are case-insensitive, and an
//! environment variable `Section__Key` is the key `Section:Key`
//! (`GoogleOAuth__ClientSecret` → `GoogleOAuth:ClientSecret`).

use std::collections::HashMap;
use std::str::FromStr;

#[derive(Debug, Clone, Default)]
pub struct Config {
    values: HashMap<String, String>,
}

impl Config {
    /// Every environment variable, `__` mapped to `:`.
    #[must_use]
    pub fn from_env() -> Self {
        Self::from_pairs(std::env::vars())
    }

    /// For tests: `("GoogleOAuth:ClientSecret", "…")` or `("GoogleOAuth__ClientSecret", "…")`.
    pub fn from_pairs<I, K, V>(pairs: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<str>,
        V: Into<String>,
    {
        let values = pairs
            .into_iter()
            .map(|(k, v)| (normalize(k.as_ref()), v.into()))
            .collect();
        Self { values }
    }

    /// The raw value, which may be empty.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&str> {
        self.values.get(&normalize(key)).map(String::as_str)
    }

    /// The value when it is set and not empty (C#'s `is { Length: > 0 }`).
    #[must_use]
    pub fn get_nonempty(&self, key: &str) -> Option<&str> {
        self.get(key).filter(|v| !v.is_empty())
    }

    /// `config.GetValue(key, default)`. An unparseable value falls back to the default.
    #[must_use]
    pub fn get_or<T: FromStr>(&self, key: &str, default: T) -> T {
        self.get(key)
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(default)
    }

    /// `ASPNETCORE_ENVIRONMENT`, then `DOTNET_ENVIRONMENT`, else Production, as ASP.NET did.
    #[must_use]
    pub fn environment(&self) -> &str {
        self.get_nonempty("ASPNETCORE_ENVIRONMENT")
            .or_else(|| self.get_nonempty("DOTNET_ENVIRONMENT"))
            .unwrap_or("Production")
    }

    #[must_use]
    pub fn is_development(&self) -> bool {
        self.environment().eq_ignore_ascii_case("Development")
    }

    /// Sets a value (tests and `main` defaults).
    pub fn set(&mut self, key: &str, value: impl Into<String>) {
        self.values.insert(normalize(key), value.into());
    }

    pub fn remove(&mut self, key: &str) {
        self.values.remove(&normalize(key));
    }
}

fn normalize(key: &str) -> String {
    key.replace("__", ":").to_ascii_lowercase()
}

/// String length as C# counts it (UTF-16 code units), for the length limits ported from C#.
#[must_use]
pub fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn double_underscore_is_a_section_separator_and_keys_ignore_case() {
        let c = Config::from_pairs([
            ("GoogleOAuth__ClientSecret", "s"),
            ("RemoteAuth:FakeUsers", "a=b"),
        ]);
        assert_eq!(c.get("googleoauth:clientsecret"), Some("s"));
        assert_eq!(c.get("REMOTEAUTH__FAKEUSERS"), Some("a=b"));
        assert_eq!(c.get("Missing:Key"), None);
    }

    #[test]
    fn environment_defaults_to_production() {
        assert!(!Config::default().is_development());
        assert!(Config::from_pairs([("ASPNETCORE_ENVIRONMENT", "Development")]).is_development());
    }

    #[test]
    fn get_or_parses_or_falls_back() {
        let c = Config::from_pairs([("A:B", "7"), ("A:C", "x")]);
        assert_eq!(c.get_or("A:B", 30), 7);
        assert_eq!(c.get_or("A:C", 30), 30);
        assert_eq!(c.get_or("A:D", 2.5), 2.5);
    }
}
