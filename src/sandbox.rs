//! The sandbox policy for the web service and each job command: which paths
//! and TCP ports the process may use after start-up. The policy itself is
//! plain data so it can be unit-tested here, on any platform; the Linux-only
//! Landlock application lives in `wikimisc::sandbox`.

use crate::config::Config;
use crate::jobs::Command;
use wikimisc::sandbox::{Policy, SandboxStatus};

const DNS: u16 = 53;
const HTTPS: u16 = 443;
const MYSQL: u16 = 3306;

/// Builds the policy for a command, or for the web service when `command` is
/// `None`. Missing paths are skipped by the policy helpers.
pub fn policy(config: &Config, command: Option<&Command>, port: u16) -> Policy {
    let mut policy = Policy::system();
    match command {
        None => {
            policy.add_read_only(&config.public_html);
            policy.add_read_only(config.data_dir.join("stats/data"));
            policy.add_read_write(&config.state_dir);
            policy.add_read_write(config.public_html.join("wp_no_image"));
            // The SPARQL CSV results go to temporary files.
            policy.add_read_write(std::env::temp_dir());
            policy.connect_tcp.extend([DNS, HTTPS, MYSQL]);
            policy.bind_tcp.insert(port);
        }
        Some(Command::NoitemsUpdate { .. }) => {
            policy.add_read_write(&config.state_dir);
            // QLever CSV results are buffered in temporary files.
            policy.add_read_write(std::env::temp_dir());
            policy.connect_tcp.extend([DNS, HTTPS]);
        }
        Some(Command::PasleimUpdate { .. }) => {
            policy.add_read_write(&config.state_dir);
            policy.connect_tcp.extend([DNS, HTTPS]);
        }
        Some(Command::MergeByIdUpdate { .. }) => {
            // SPARQL CSV results are buffered in temporary files.
            policy.add_read_write(std::env::temp_dir());
            policy.connect_tcp.extend([DNS, HTTPS, MYSQL]);
        }
        Some(
            Command::DuplicityUpdate { .. }
            | Command::DuplicityCandidates { .. }
            | Command::UserScriptsUpdate { .. }
            | Command::Specieswiki { .. },
        ) => {
            policy.connect_tcp.extend([DNS, HTTPS, MYSQL]);
        }
    }
    policy
}

/// Reports the sandbox status to telemetry as `wikidata_todo_sandbox_enforced`
/// (0 off/not enforced, 1 partial, 2 fully) and `wikidata_todo_sandbox_abi`.
pub fn report_telemetry(status: SandboxStatus, abi: u8) {
    let level = match status {
        SandboxStatus::NotEnforced => 0.0,
        SandboxStatus::PartiallyEnforced => 1.0,
        SandboxStatus::FullyEnforced => 2.0,
    };
    wikimisc::metrics::gauge!("wikidata_todo_sandbox_enforced").set(level);
    wikimisc::metrics::gauge!("wikidata_todo_sandbox_abi").set(f64::from(abi));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    struct Fixture {
        config: Config,
        root: std::path::PathBuf,
        _dir: tempfile::TempDir,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for sub in ["public_html", "public_html/wp_no_image", "data", "data/stats/data", "data/wikidata_todo_rs_state"]
        {
            std::fs::create_dir_all(root.join(sub)).unwrap();
        }
        for secret in ["replica.my.cnf", "oauth.ini", "reinheitsgebot.conf"] {
            std::fs::write(root.join(secret), "").unwrap();
        }
        let path = root.join("config.json");
        std::fs::write(
            &path,
            r#"{
                "public_html": "public_html",
                "data_dir": "data",
                "replica_credentials": "replica.my.cnf",
                "oauth": "oauth.ini",
                "bot_credentials": "reinheitsgebot.conf"
            }"#,
        )
        .unwrap();
        Fixture { config: Config::load(&path).unwrap(), root: root.to_path_buf(), _dir: dir }
    }

    fn canonical(path: &Path) -> std::path::PathBuf {
        path.canonicalize().unwrap()
    }

    fn contains(paths: &[std::path::PathBuf], path: &Path) -> bool {
        paths.iter().any(|p| *p == canonical(path))
    }

    fn project_paths(policy: &Policy) -> Vec<&std::path::PathBuf> {
        policy.read_only.iter().chain(&policy.read_write).collect()
    }

    #[test]
    fn web_service_gets_its_data_state_writes_and_port() {
        let fixture = fixture();
        let config = &fixture.config;
        let policy = policy(config, None, 8123);
        assert!(contains(&policy.read_only, &config.public_html));
        assert!(contains(&policy.read_only, &config.data_dir.join("stats/data")));
        assert!(contains(&policy.read_write, &config.state_dir));
        assert!(contains(&policy.read_write, &config.public_html.join("wp_no_image")));
        assert!(contains(&policy.read_write, &std::env::temp_dir()));
        assert_eq!(policy.connect_tcp, [53, 443, 3306].into_iter().collect());
        assert_eq!(policy.bind_tcp, [8123].into_iter().collect());
    }

    #[test]
    fn noitems_may_write_state_and_temp_only() {
        let fixture = fixture();
        let command = Command::NoitemsUpdate { dry_run: false };
        let policy = policy(&fixture.config, Some(&command), 8000);
        assert!(contains(&policy.read_write, &fixture.config.state_dir));
        assert!(contains(&policy.read_write, &std::env::temp_dir()));
        assert_eq!(policy.read_write.len(), 2);
        assert_eq!(policy.connect_tcp, [53, 443].into_iter().collect());
        assert!(policy.bind_tcp.is_empty());
        assert!(policy.read_only.iter().all(|p| !p.starts_with(canonical(&fixture.root))));
    }

    #[test]
    fn pasleim_may_write_state_only() {
        let fixture = fixture();
        let command = Command::PasleimUpdate { dry_run: false };
        let policy = policy(&fixture.config, Some(&command), 8000);
        assert!(contains(&policy.read_write, &fixture.config.state_dir));
        assert_eq!(policy.read_write.len(), 1);
        assert_eq!(policy.connect_tcp, [53, 443].into_iter().collect());
        assert!(policy.bind_tcp.is_empty());
        assert!(policy.read_only.iter().all(|p| !p.starts_with(canonical(&fixture.root))));
    }

    #[test]
    fn merge_by_id_may_write_temp_only() {
        let fixture = fixture();
        let command = Command::MergeByIdUpdate { dry_run: false, properties: vec![] };
        let policy = policy(&fixture.config, Some(&command), 8000);
        assert!(contains(&policy.read_write, &std::env::temp_dir()));
        assert_eq!(policy.read_write.len(), 1);
        assert_eq!(policy.connect_tcp, [53, 443, 3306].into_iter().collect());
        assert!(policy.bind_tcp.is_empty());
        assert!(policy.read_only.iter().all(|p| !p.starts_with(canonical(&fixture.root))));
    }

    #[test]
    fn other_jobs_cannot_write_or_bind() {
        let fixture = fixture();
        let commands = [
            Command::DuplicityUpdate { dry_run: false, wikis: vec![] },
            Command::DuplicityCandidates { dry_run: false, rounds: 100 },
            Command::UserScriptsUpdate { dry_run: false },
            Command::Specieswiki { dry_run: false, titles: vec![] },
        ];
        for command in &commands {
            let policy = policy(&fixture.config, Some(command), 8000);
            assert!(policy.read_write.is_empty(), "{command:?}");
            assert!(policy.bind_tcp.is_empty(), "{command:?}");
            assert_eq!(policy.connect_tcp, [53, 443, 3306].into_iter().collect(), "{command:?}");
            assert!(policy.read_only.iter().all(|p| !p.starts_with(canonical(&fixture.root))), "{command:?}");
        }
    }

    #[test]
    fn credentials_config_and_home_are_never_granted() {
        let fixture = fixture();
        let config = &fixture.config;
        let sensitive = [
            config.replica_credentials.clone(),
            config.oauth.clone(),
            config.bot_credentials.clone(),
            fixture.root.join("config.json"),
        ];
        let mut commands: Vec<Option<Command>> = vec![None];
        commands.extend(
            [
                Command::NoitemsUpdate { dry_run: false },
                Command::PasleimUpdate { dry_run: false },
                Command::MergeByIdUpdate { dry_run: false, properties: vec![] },
                Command::DuplicityUpdate { dry_run: false, wikis: vec![] },
                Command::DuplicityCandidates { dry_run: false, rounds: 100 },
                Command::UserScriptsUpdate { dry_run: false },
                Command::Specieswiki { dry_run: false, titles: vec![] },
            ]
            .into_iter()
            .map(Some),
        );
        let root = canonical(&fixture.root);
        // The web policy grants the temp dir for SPARQL results; the test
        // fixture lives in it, so skip it in the ancestor checks.
        let temp = canonical(&std::env::temp_dir());
        for command in &commands {
            let policy = policy(config, command.as_ref(), 8000);
            for path in &sensitive {
                let path = canonical(path);
                for granted in project_paths(&policy) {
                    assert!(*granted != path, "{command:?} granted {}", path.display());
                    if **granted != temp {
                        assert!(
                            !path.starts_with(granted),
                            "{command:?} granted {} (contains {})",
                            granted.display(),
                            path.display()
                        );
                    }
                }
            }
            for granted in project_paths(&policy) {
                assert!(*granted != root, "{command:?} granted the home directory");
                assert!(!granted.ends_with("environ"), "{command:?} granted environ");
                assert!(*granted != Path::new("/proc") && *granted != Path::new("/proc/self"));
                if **granted != temp {
                    assert!(!root.starts_with(granted), "{command:?} granted {} above home", granted.display());
                }
            }
            if let Some(home) =
                std::env::var_os("HOME").map(std::path::PathBuf::from).and_then(|p| p.canonicalize().ok())
            {
                for granted in project_paths(&policy) {
                    assert!(*granted != home, "{command:?} granted $HOME");
                    if **granted != temp {
                        assert!(!home.starts_with(granted), "{command:?} granted {} above $HOME", granted.display());
                    }
                }
            }
        }
    }
}
