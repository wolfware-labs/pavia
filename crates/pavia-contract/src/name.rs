//! The name grammars for manifests (§12.2), channels (§10.1), datagrams (§11.2) and groups (§13.2).

/// Whether `name` matches `[A-Za-z_][A-Za-z0-9_]*`, the grammar of type, field, variant, service, method,
/// param and datagram topic names (§12.2).
///
/// ```
/// use pavia_contract::name::is_valid;
///
/// assert!(is_valid("sent_at"));
/// assert!(!is_valid("foo-bar"));
/// assert!(!is_valid("Größe"));
/// ```
#[must_use]
pub fn is_valid(name: &str) -> bool {
  let mut bytes = name.bytes();
  bytes.next().is_some_and(|first| first == b'_' || first.is_ascii_alphabetic())
    && bytes.all(|byte| byte == b'_' || byte.is_ascii_alphanumeric())
}

/// Whether `namespace` is a channel namespace (§12.2): 1 to 255 bytes of the channel name characters of
/// §10.1, `[A-Za-z0-9_\-./@]`, without the `:` that separates a namespace from the rest of a channel name.
///
/// ```
/// use pavia_contract::name::is_valid_namespace;
///
/// assert!(is_valid_namespace("room"));
/// assert!(is_valid_namespace("team.ops-1@eu"));
/// assert!(!is_valid_namespace("room:x"));
/// ```
#[must_use]
pub fn is_valid_namespace(namespace: &str) -> bool {
  (1..=255).contains(&namespace.len()) && namespace.bytes().all(is_name_byte)
}

/// Checks the length and characters shared by channel, datagram and group names (§10.1, §11.2, §13.2).
/// Channel namespaces and datagram topics have additional rules.
///
/// ```
/// use pavia_contract::name::is_valid_routing_name;
///
/// assert!(is_valid_routing_name("room:42"));
/// assert!(!is_valid_routing_name("room 42"));
/// ```
#[must_use]
pub fn is_valid_routing_name(name: &str) -> bool {
  (1..=255).contains(&name.len()) && name.bytes().all(|byte| byte == b':' || is_name_byte(byte))
}

/// Whether `byte` belongs to the channel name character set apart from the namespace separator.
fn is_name_byte(byte: u8) -> bool {
  byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b'/' | b'@')
}

#[doc = "Whether a manifest name matches the §12.2 grammar and fits its byte limit."]
#[must_use]
pub fn is_valid_manifest_name(name: &str) -> bool {
  name.len() <= crate::manifest::MAX_NAME_BYTES && is_valid(name)
}

#[cfg(test)]
mod tests;
