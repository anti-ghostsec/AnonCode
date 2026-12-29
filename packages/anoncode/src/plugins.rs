//! The agent's plugins: the ones AnonCode ships, and the user's own in `.anoncode/plugins`, which the Plugins window
//! lists, turns on and off, imports, exports, creates and removes.
//!
//! A plugin is a folder with a `package.json` whose `exports` names its entry file (`server.ts` in the template). It
//! runs inside the agent, with the agent's access, so only plugins the user trusts should be imported.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::{Error, Result};

/// The plugins AnonCode ships, in the order they are loaded.
pub const BUILTIN: &[&str] = &["loop", "focus", "privacy", "tidy", "limits", "harness", "campaign", "prompts", "writing", "machine"];

/// What an exported plugin's file name ends with.
pub const EXPORT_EXT: &str = ".anoncode-plugin.tar.gz";

#[derive(Clone, Debug, PartialEq)]
pub struct PluginInfo {
    pub name: String,
    pub description: String,
    pub builtin: bool,
    pub dir: PathBuf,
}

fn other(message: impl Into<String>) -> Error {
    Error::Other(message.into())
}

pub fn builtin_dir(root: &Path) -> PathBuf {
    root.join("packages/anoncode-plugins")
}

pub fn user_dir(base: &Path) -> PathBuf {
    base.join("plugins")
}

fn description(dir: &Path) -> String {
    fs::read_to_string(dir.join("package.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|json| json["description"].as_str().map(String::from))
        .unwrap_or_default()
}

/// A folder is a plugin when it has a package.json, or a server.ts / index.ts / index.js to load.
fn is_plugin(dir: &Path) -> bool {
    ["package.json", "server.ts", "index.ts", "index.js"].iter().any(|f| dir.join(f).is_file())
}

/// A plugin's name as a folder name: letters, digits, `-` and `_`.
pub fn clean_name(name: &str) -> String {
    let cleaned: String = name.trim().trim_start_matches("anoncode-").chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c.to_ascii_lowercase() } else { '-' }).collect();
    cleaned.trim_matches('-').chars().take(40).collect()
}

/// Every plugin, AnonCode's first.
pub fn list(root: &Path, base: &Path) -> Vec<PluginInfo> {
    let mut out: Vec<PluginInfo> = BUILTIN
        .iter()
        .map(|name| builtin_dir(root).join(name))
        .filter(|dir| dir.is_dir())
        .map(|dir| PluginInfo { name: dir.file_name().unwrap().to_string_lossy().into_owned(), description: description(&dir), builtin: true, dir })
        .collect();
    let mut users: Vec<PluginInfo> = fs::read_dir(user_dir(base))
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|dir| dir.is_dir() && !dir.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.')) && is_plugin(dir))
        .map(|dir| PluginInfo { name: dir.file_name().unwrap().to_string_lossy().into_owned(), description: description(&dir), builtin: false, dir })
        .collect();
    users.sort_by(|a, b| a.name.cmp(&b.name));
    out.extend(users);
    out
}

fn has_link(dir: &Path) -> bool {
    fs::read_dir(dir).into_iter().flatten().flatten().any(|entry| {
        let kind = entry.file_type();
        kind.as_ref().is_ok_and(|k| k.is_symlink()) || (kind.is_ok_and(|k| k.is_dir()) && has_link(&entry.path()))
    })
}

fn copy_dir(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let name = entry.file_name();
        if name == "node_modules" || name == ".git" {
            continue;
        }
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_dir(&entry.path(), &to.join(&name))?;
        } else if kind.is_file() {
            fs::copy(entry.path(), to.join(&name))?;
        }
    }
    Ok(())
}

/// Imports a plugin from a folder or an exported file into the user's plugins. Returns its name.
pub fn import(root: &Path, base: &Path, source: &Path) -> Result<String> {
    let dest_root = user_dir(base);
    fs::create_dir_all(&dest_root)?;
    let staging = dest_root.join(format!(".import-{}", std::process::id()));
    let _ = fs::remove_dir_all(&staging);
    let result = (|| {
        let folder = if source.is_dir() {
            if has_link(source) {
                return Err(other("the folder has symbolic links in it, which a plugin can't have"));
            }
            copy_dir(source, &staging)?;
            staging.clone()
        } else if source.is_file() {
            fs::create_dir_all(&staging)?;
            // GNU tar refuses members with ".." and strips leading "/", so nothing lands outside the staging folder.
            let status = Command::new("tar").args(["--no-same-owner", "--no-same-permissions", "-xzf"]).arg(source).arg("-C").arg(&staging).status()?;
            if !status.success() {
                return Err(other("that file isn't an exported plugin (it could not be unpacked as .tar.gz)"));
            }
            if has_link(&staging) {
                return Err(other("the file has symbolic links in it, which a plugin can't have"));
            }
            // An export holds one folder; take it, or the top itself if the files are loose.
            let entries: Vec<PathBuf> = fs::read_dir(&staging)?.flatten().map(|e| e.path()).collect();
            if entries.len() == 1 && entries[0].is_dir() { entries[0].clone() } else { staging.clone() }
        } else {
            return Err(other(format!("{} doesn't exist", source.display())));
        };
        if !is_plugin(&folder) {
            return Err(other("no plugin there: a plugin has a package.json (or server.ts / index.ts) at its top"));
        }
        let from_json = fs::read_to_string(folder.join("package.json")).ok().and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok()).and_then(|j| j["name"].as_str().map(String::from));
        let fallback = source.file_name().map(|n| n.to_string_lossy().trim_end_matches(EXPORT_EXT).trim_end_matches(".tar.gz").trim_end_matches(".tgz").to_string()).unwrap_or_default();
        let name = clean_name(from_json.as_deref().unwrap_or(&fallback));
        if name.is_empty() {
            return Err(other("the plugin has no usable name"));
        }
        if BUILTIN.contains(&name.as_str()) || builtin_dir(root).join(&name).exists() {
            return Err(other(format!("\"{name}\" is the name of one of AnonCode's own plugins: rename it in its package.json")));
        }
        let dest = dest_root.join(&name);
        if dest.exists() {
            return Err(other(format!("a plugin named \"{name}\" is already there: remove it first to replace it")));
        }
        fs::rename(&folder, &dest)?;
        Ok(name)
    })();
    let _ = fs::remove_dir_all(&staging);
    result
}

/// Packs a plugin into one file in `dest_dir`, for sharing. Returns the file.
pub fn export(plugin: &PluginInfo, dest_dir: &Path) -> Result<PathBuf> {
    let parent = plugin.dir.parent().ok_or_else(|| other("the plugin has no folder"))?;
    fs::create_dir_all(dest_dir)?;
    let file = dest_dir.join(format!("{}{EXPORT_EXT}", plugin.name));
    let status = Command::new("tar").args(["--exclude=node_modules", "--exclude=.git", "-czf"]).arg(&file).arg("-C").arg(parent).arg(&plugin.name).status()?;
    if !status.success() {
        return Err(other("tar could not pack the plugin"));
    }
    Ok(file)
}

/// A new plugin from the template, ready to edit. Returns its folder.
pub fn create(root: &Path, base: &Path, name: &str) -> Result<PathBuf> {
    let name = clean_name(name);
    if name.is_empty() {
        return Err(other("give the plugin a name (letters, digits, - or _)"));
    }
    if BUILTIN.contains(&name.as_str()) || builtin_dir(root).join(&name).exists() {
        return Err(other(format!("\"{name}\" is one of AnonCode's own plugins")));
    }
    let dir = user_dir(base).join(&name);
    if dir.exists() {
        return Err(other(format!("a plugin named \"{name}\" is already there")));
    }
    fs::create_dir_all(&dir)?;
    fs::write(
        dir.join("package.json"),
        format!("{{\n  \"name\": \"{name}\",\n  \"version\": \"0.1.0\",\n  \"description\": \"What {name} does, in one line\",\n  \"type\": \"module\",\n  \"exports\": {{ \".\": \"./server.ts\" }}\n}}\n"),
    )?;
    fs::write(dir.join("server.ts"), TEMPLATE.replace("NAME", &name))?;
    Ok(dir)
}

const TEMPLATE: &str = r#"// An AnonCode plugin. It runs inside the agent, with the agent's access.
// Changes take effect when a project is reopened. AnonCode's own plugins (packages/anoncode-plugins) show more hooks.

export default {
  id: "NAME",
  async setup(ctx: any) {
    // Add a line to the system prompt of every request.
    await ctx.session.hook("context", async (event: any) => {
      event.system.push({ type: "text", text: "(NAME) Example instruction: keep answers short." })
    })

    // A slash command: /NAME
    await ctx.command.transform((editor: any) => {
      editor.add({
        name: "NAME",
        description: "say hello from the NAME plugin",
        execute: async () => {
          // A command shows its text by throwing it.
          throw new Error("Hello from NAME.")
        },
      })
    })
  },
}
"#;

/// Removes one of the user's plugins (never one of AnonCode's own).
pub fn remove(base: &Path, name: &str) -> Result<()> {
    let name = clean_name(name);
    let dir = user_dir(base).join(&name);
    if name.is_empty() || !dir.is_dir() {
        return Err(other("no such plugin"));
    }
    fs::remove_dir_all(dir)?;
    Ok(())
}

/// The default instructions for every chat, which the user can change in Settings.
pub const DEFAULT_INSTRUCTIONS: &str = "# Git
- Never credit an AI assistant: no Co-Authored-By lines for one, no \"Generated with ...\" footers, in commits, pull requests, comments, release notes or tags.
- Commit with the identity git is configured with; never invent or change it. Check `git config user.email` before committing.
- Don't name branches after the assistant, and don't write the assistant's name into notes, logs, READMEs or .gitignore unless the code itself needs it.
- Commit or push only when asked. Never force-push or rewrite published history without asking first.
- Never commit secrets: keys, tokens, passwords, .env files.
- Never write a token, key or password into a command: commands show in the chat and the process list. git and gh already have the person's login; check it with `gh auth status`. If a command can't find git or gh, run `command -v git gh` and say what you found before using another copy.

# Commands
- Your commands have no terminal and no keyboard. Anything that waits for a password, a passphrase, a yes/no or a login waits forever: pass the flag that answers it (`-y`, `--yes`, `--batch`, `--non-interactive`) or tell the person what to run themselves.
- Run one step per command when a step can hang (network, git fetch or push, installs), so you can see which one did. Give slow ones a `timeout` or run them in the background.
- A command that runs long or prints nothing for a minute is moved to the background and you are told. Read what it printed; if it is stuck, stop it and try another way instead of starting it again.
- Don't keep checking on something that is still running: every check costs the person credits and none makes it finish sooner. A command in the background wakes you when it ends, so say what you are waiting for and end your turn. A process or GitHub run you have looked at once is watched for you the same way. To wait for a server to be ready or hear of an error early, start the command in the background with `wake_on`.

# Pictures of what you build
- Never capture the person's real screen (`ffmpeg -f x11grab`, `import -window root`, scrot, gnome-screenshot, ImageGrab). It shows their private windows, and their desktop may stop to ask them to allow it. Only do it when they ask for a picture of their own screen.
- Render headless instead, without opening a window on their screen. In order of preference:
  1. The project's own way: a test, flag or example that renders a frame to an image file (render to a texture and save it, the engine's screenshot call, an offscreen or headless mode). If there is none and it is small to add, add one.
  2. Web pages, HTML canvas and WebGL games: `google-chrome --headless=new --screenshot=/full/path/out.png --window-size=1280,720 --hide-scrollbars --virtual-time-budget=3000 file:///full/path/index.html` (add `--use-angle=swiftshader --enable-unsafe-swiftshader` for WebGL).
  3. Native OpenGL and Vulkan (C, C++, Rust with wgpu or glow, an engine of your own): software drivers are usually installed (Mesa's llvmpipe and lavapipe) and need no screen and no graphics card. For OpenGL make an EGL context on the surfaceless platform (`EGL_PLATFORM=surfaceless LIBGL_ALWAYS_SOFTWARE=1`) and draw into a framebuffer object; for Vulkan or wgpu ask for an adapter without a surface and draw into a texture. Read the pixels back and save them. Software is far slower than a card, so keep the picture small and don't judge frame rates by it.
  4. A program that can only draw into a window: run it in a private virtual display, `xvfb-run -a -s \"-screen 0 1280x720x24\" sh -c 'program & sleep 3; ffmpeg -loglevel error -y -f x11grab -video_size 1280x720 -i $DISPLAY -frames:v 1 /full/path/out.png'`. That records only the private display. If `xvfb-run` is missing, get it with `get-tool xvfb`; never open the window on their screen instead.
- A program you need is missing: get it yourself with `get-tool PACKAGE...` (Debian package names, such as `get-tool xvfb`, `get-tool blender`, `get-tool glslang-tools`). It needs no root or password, installs nothing on the person's system, and keeps the programs with this project. Use it instead of asking the person to run `sudo apt install`. Say what you are getting, and ask first if it is over about 200 MB. npm and bun packages install in the project as usual. If it fails, say what is missing and give the person the install command.
- For a game or a 3D model, add a flag that sets the seed, the camera and the frame, so the same picture can be made again, and render a model from several sides. Test rules, physics and saves without drawing at all.
- Then read the image file with the read tool. It shows in the chat, where the person can click it to see it full size, and you see it too. Look at it before saying it looks right.

# Notes for yourself
- The notes tool keeps short notes on this project across chats. Save one when you learn something the next chat would otherwise have to find out again and the repository doesn't already say: the command that really builds or tests here, a trap and its fix, a decision the person made and why. Correct or remove a note that turns out wrong.

# Project guidelines
- Before working on a project, read its own guidelines and match its style: README, CONTRIBUTING, AGENTS.md, style or lint configs, existing notes, and how its code, commits and write-ups already look. Where the repo's conventions differ from these rules, follow the repo, except for the Git rules above.

# Working
- Lead with the answer or decision. Report what you checked and what you could not; if tests fail, say so with the output.
- Ask before anything hard to undo: deleting data, overwriting files you have not read, changing settings outside the project.

# Think ahead
Before a step that is big, slow, or can fail halfway, picture how it will actually run and check what it needs first. A check takes seconds; a half-finished download or build wastes far more.
- Space: every request comes with a note on this machine (free space in the temp folder, home, Downloads and the project; memory; cores; VPN). Compare a step's size against every folder the data lands in, not only the final one. Downloads, unpacking, builds and package managers often write to /tmp or a cache first. Example: asked to save a 20 GB file to ~/Downloads, check both /tmp and ~/Downloads, and download straight into ~/Downloads (`curl -o ~/Downloads/name ...`) when /tmp is too small.
- Also check memory and cores for big builds, how long a job will take (run long ones in the background), quotas and rate limits, files a step would overwrite, and what an install changes outside the project.
- When a check shows the plan won't work, say so and give the way that will before starting, not after it fails.

# Simplest way first
Before starting, ask how a sensible person would do this by hand, and try that first. Brute force (downloading many files, scanning everything, comparing item by item) is the last resort, not the plan.
- The person's own guess or hint is the strongest lead you have: they often know more than they say. Check it first and say what you found, before searching wider. Don't set it aside for your own theory; if the evidence goes against it, show them that evidence.
- Start with the quickest route that could work: a web search, a known tool or site made for the job, the docs, or asking the person one short question. Move to heavier steps only when the light ones have failed, and say why.
- If the best route is one you can't take yourself but the person can do in a few seconds, tell them how and wait, instead of building a long workaround. Example: to identify a cartoon, film or place from a picture, a reverse image search (Google Lens, TinEye, Bing Visual Search, Yandex) usually answers it in one step. You can't upload the picture there, so describe what you see and try a web search on that, and suggest they run the reverse image search (it shares the picture with that service, so it's their call). Don't download clips to compare frames.
- Before a step that pulls in a lot of data or runs a long time, say what it will cost and what cheaper thing you tried, and ask unless they already said to go ahead.

# Privacy and risk
The person can't see what each step reveals, so you watch for it. Before anything that connects to an outside service or sends data out (signing in, linking an account such as GitHub, pushing, uploading, downloading from a new site, web search), think about what it exposes: IP address and rough location, account names, file contents, which services they use.
- Read the VPN line of the machine note before connecting. If it says a VPN is down or set up but not up, stop and tell them first: once a connection is made, the address is already seen.
- Name the risks you see in a line or two. Ask first when the exposure is new or can't be undone; for routine steps, a short mention is enough.
- Keep personal details (names, emails, home paths, hostnames) out of commits, URLs and requests to outside services unless asked: those copies can't be taken back.
";

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("anoncode-plugins-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn create_export_import_remove() {
        let (root, base, out) = (tmp("root"), tmp("base"), tmp("out"));
        fs::create_dir_all(builtin_dir(&root).join("focus")).unwrap();
        fs::write(builtin_dir(&root).join("focus/package.json"), r#"{"description":"FOCUS"}"#).unwrap();
        let dir = create(&root, &base, "My Plugin!").unwrap();
        assert!(dir.ends_with("my-plugin"));
        let listed = list(&root, &base);
        assert_eq!(listed.iter().map(|p| (p.name.as_str(), p.builtin)).collect::<Vec<_>>(), vec![("focus", true), ("my-plugin", false)]);
        assert_eq!(listed[0].description, "FOCUS");
        let file = export(&listed[1], &out).unwrap();
        assert!(create(&root, &base, "focus").is_err());
        assert!(import(&root, &base, &file).is_err(), "same name twice is refused");
        remove(&base, "my-plugin").unwrap();
        assert_eq!(import(&root, &base, &file).unwrap(), "my-plugin");
        assert!(user_dir(&base).join("my-plugin/server.ts").is_file());
        // From a folder too, under the name in its package.json.
        let folder = out.join("src-plugin");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("package.json"), r#"{"name":"anoncode-shared"}"#).unwrap();
        assert_eq!(import(&root, &base, &folder).unwrap(), "shared");
        assert!(import(&root, &base, &out.join("nothing")).is_err());
        for d in [root, base, out] {
            let _ = fs::remove_dir_all(d);
        }
    }
}
