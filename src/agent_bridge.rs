use std::path::PathBuf;

#[cfg(test)]
#[path = "agent_bridge/legacy.rs"]
mod legacy;

fn env_path_value(name: &str) -> Option<String> {
    match std::env::var(name) {
        Ok(value) => Some(value),
        Err(std::env::VarError::NotPresent) => None,
        Err(std::env::VarError::NotUnicode(_)) => {
            eprintln!("agent bridge environment variable {name} is not valid UTF-8");
            None
        }
    }
}

pub(crate) fn socket_path_from_env() -> Option<PathBuf> {
    let socket = env_path_value("PROPHESEE_AGENT_BRIDGE_SOCKET");
    let directory = env_path_value("PROPHESEE_AGENT_BRIDGE_DIR");
    resolve_socket_path(socket.as_deref(), directory.as_deref())
}

pub(crate) fn resolve_socket_path(
    socket: Option<&str>,
    directory: Option<&str>,
) -> Option<PathBuf> {
    if let Some(socket) = socket.filter(|value| !value.is_empty()) {
        return Some(PathBuf::from(socket));
    }
    directory
        .filter(|value| !value.is_empty())
        .map(|value| PathBuf::from(value).join("bridge.sock"))
}

#[cfg(test)]
mod tests {
    use super::resolve_socket_path;
    use std::path::PathBuf;

    #[test]
    fn socket_path_resolution_prefers_socket_then_directory() {
        assert_eq!(
            resolve_socket_path(Some("selected.sock"), Some("bridge-dir")),
            Some(PathBuf::from("selected.sock"))
        );
        assert_eq!(
            resolve_socket_path(None, Some("bridge-dir")),
            Some(PathBuf::from("bridge-dir").join("bridge.sock"))
        );
        assert_eq!(
            resolve_socket_path(Some(""), Some("bridge-dir")),
            Some(PathBuf::from("bridge-dir").join("bridge.sock"))
        );
        assert_eq!(resolve_socket_path(None, None), None);
    }
}
