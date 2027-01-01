use regex::Regex;
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    process::Command,
};

use crate::config::configs::{EmmyrcWorkspacePathConfig, EmmyrcWorkspacePathItem};

pub struct PreProcessContext {
    workspace: PathBuf,
    luarocks_deploy_dir: String,
    placeholder_regex: Option<Regex>,
    env_var_regex: Option<Regex>,
}

impl PreProcessContext {
    pub fn new(workspace: PathBuf) -> Self {
        let luarocks_deploy_dir = get_luarocks_deploy_dir();

        Self {
            workspace,
            luarocks_deploy_dir,
            env_var_regex: match Regex::new(r"\$(\w+)") {
                Ok(re) => Some(re),
                Err(_) => {
                    log::error!(
                        "Warning: Failed to create regex for environment variable replacement"
                    );
                    None
                }
            },
            placeholder_regex: match Regex::new(r"\{([^}]+)\}") {
                Ok(re) => Some(re),
                Err(_) => {
                    log::error!(
                        "Warning: Failed to create regex for environment variable replacement"
                    );
                    None
                }
            },
        }
    }

    pub fn process_and_dedup_string<'a>(
        &self,
        iter: impl Iterator<Item = &'a String>,
    ) -> Vec<String> {
        let mut seen = HashSet::new();
        iter.map(|root| self.pre_process_path(root))
            .filter(|path| seen.insert(path.clone()))
            .collect()
    }

    /// library / packages
    pub fn process_and_dedup_workspace_path_items<'a>(
        &mut self,
        iter: impl Iterator<Item = &'a EmmyrcWorkspacePathItem>,
    ) -> Vec<EmmyrcWorkspacePathItem> {
        let mut seen = HashSet::new();
        iter.map(|root| self.pre_process_workspace_path_item(root))
            .filter(|path| seen.insert(path.clone()))
            .collect()
    }

    fn pre_process_path(&self, path: &str) -> String {
        let mut path = path.to_string();
        path = self.replace_env_var(&path);
        // ${workspaceFolder}  == {workspaceFolder}
        path = path.replace("$", "");
        let workspace_str = match self.workspace.to_str() {
            Some(path) => path,
            None => {
                log::error!("Warning: workspace path is not valid UTF-8");
                return path;
            }
        };

        path = self.replace_placeholders(&path, workspace_str);

        // Only `~`, `~/...` and `~\...` are home-directory shorthands. Anything
        // else starting with `~` (for example `~user` or a non-ASCII name) is a
        // regular relative path.
        let tilde_rest = if path == "~" {
            Some("")
        } else if let Some(rest) = path.strip_prefix("~/") {
            Some(rest)
        } else {
            path.strip_prefix("~\\")
        };
        if let Some(rest) = tilde_rest {
            let home_dir = match dirs::home_dir() {
                Some(path) => path,
                None => {
                    log::error!("Warning: Home directory not found");
                    return path;
                }
            };
            let joined = if rest.is_empty() {
                home_dir
            } else {
                home_dir.join(rest)
            };
            path = path_to_string(joined, &path);
        } else if let Some(rest) = path.strip_prefix("./") {
            path = path_to_string(self.workspace.join(rest), &path);
        } else if Path::new(&path).is_absolute() {
            // Already absolute; nothing to resolve.
        } else {
            path = path_to_string(self.workspace.join(&path), &path);
        }

        path
    }

    fn pre_process_workspace_path_item(
        &mut self,
        item: &EmmyrcWorkspacePathItem,
    ) -> EmmyrcWorkspacePathItem {
        match item {
            EmmyrcWorkspacePathItem::Path(p) => {
                let processed_path = self.pre_process_path(p);
                EmmyrcWorkspacePathItem::Path(processed_path)
            }
            EmmyrcWorkspacePathItem::Config(config) => {
                let processed_path = self.pre_process_path(&config.path);
                let old_workspace = self.workspace.clone();
                self.workspace = PathBuf::from(&processed_path);
                let processed_ignore_dir = config
                    .ignore_dir
                    .iter()
                    .map(|d| self.pre_process_path(d))
                    .collect();
                self.workspace = old_workspace;
                let processed_ignore_globs = config.ignore_globs.clone();

                EmmyrcWorkspacePathItem::Config(EmmyrcWorkspacePathConfig {
                    path: processed_path,
                    ignore_dir: processed_ignore_dir,
                    ignore_globs: processed_ignore_globs,
                })
            }
        }
    }

    // compact luals
    fn replace_env_var(&self, path: &str) -> String {
        let re = match &self.env_var_regex {
            Some(re) => re,
            None => return path.to_string(),
        };
        re.replace_all(path, |caps: &regex::Captures| {
            let key = &caps[1];
            std::env::var(key).unwrap_or_else(|_| {
                log::error!("Warning: Environment variable {} is not set", key);
                String::new()
            })
        })
        .to_string()
    }

    fn replace_placeholders(&self, input: &str, workspace_folder: &str) -> String {
        let re = match &self.placeholder_regex {
            Some(re) => re,
            None => return input.to_string(),
        };
        re.replace_all(input, |caps: &regex::Captures| {
            let key = &caps[1];
            if key == "workspaceFolder" {
                workspace_folder.to_string()
            } else if let Some(env_name) = key.strip_prefix("env:") {
                std::env::var(env_name).unwrap_or_default()
            } else if key == "luarocks" {
                self.luarocks_deploy_dir.clone()
            } else {
                caps[0].to_string()
            }
        })
        .to_string()
    }
}

/// Converts a processed path back to the `String` config representation.
///
/// Configuration values are UTF-8 strings, so a non-UTF-8 join result cannot be
/// represented without corrupting it. In that case keep the original value
/// instead of lossily rewriting the path.
fn path_to_string(path: PathBuf, fallback: &str) -> String {
    match path.into_os_string().into_string() {
        Ok(path) => path,
        Err(_) => {
            log::error!("Warning: processed path is not valid UTF-8, keeping the original path");
            fallback.to_string()
        }
    }
}

fn get_luarocks_deploy_dir() -> String {
    Command::new("luarocks")
        .args(["config", "deploy_lua_dir"])
        .output()
        .ok()
        .and_then(|output| {
            if output.status.success() {
                Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
            } else {
                None
            }
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::PreProcessContext;
    use std::path::PathBuf;

    #[test]
    fn tilde_expansion_only_matches_home_shorthand() {
        let workspace = PathBuf::from("workspace-root");
        let context = PreProcessContext::new(workspace.clone());

        // Inputs that must not be treated as `~` expansion and must not panic.
        for input in ["", "~用", "~other"] {
            let processed = context.pre_process_path(input);
            assert_eq!(PathBuf::from(&processed), workspace.join(input));
            assert!(!processed.contains('\u{fffd}'));
        }

        if let Some(home) = dirs::home_dir() {
            assert_eq!(PathBuf::from(context.pre_process_path("~")), home);
            assert_eq!(PathBuf::from(context.pre_process_path("~/")), home);
            assert_eq!(
                PathBuf::from(context.pre_process_path("~/x")),
                home.join("x")
            );
            assert_eq!(
                PathBuf::from(context.pre_process_path("~\\x")),
                home.join("x")
            );
            assert_eq!(
                PathBuf::from(context.pre_process_path("~/../x")),
                home.join("../x")
            );
        }
    }

    #[test]
    fn dedup_does_not_panic_on_edge_paths() {
        let context = PreProcessContext::new(PathBuf::from("workspace-root"));
        let inputs = [
            "".to_string(),
            "~".to_string(),
            "~/".to_string(),
            "~\\x".to_string(),
            "~用".to_string(),
            "~other".to_string(),
            "~/../x".to_string(),
        ];
        let processed = context.process_and_dedup_string(inputs.iter());
        assert!(!processed.is_empty());
    }
}
