//! `screenfast project …` commands.

use std::path::{Path, PathBuf};

use ezdit_model::{Project, factory};
use ezdit_storage::{Bundle, LibraryStore, ProjectBundle, delete_bundle};
use serde_json::{Value, json};

use super::parse;
use super::parse::{Args, CliError, usage};
use super::{Ctx, Globals, Outcome, clip_count, error, open_library, record_in_library};

/// Dispatches the `project` subcommand.
pub(crate) fn run(globals: &Globals, tail: &[String]) -> Result<Outcome, CliError> {
    let Some(command) = tail.first() else {
        return Err(usage(
            "`project` needs a subcommand: list, create, info, rename, delete, dump",
        ));
    };
    let args = Args::parse(&tail[1..])?;
    match command.as_str() {
        "list" => list(globals, &args),
        "create" => create(globals, &args),
        "info" => info(globals, &args),
        "rename" => rename(globals, &args),
        "delete" => delete(globals, &args),
        "dump" => dump(globals, &args),
        other => Err(usage(format!(
            "unknown project subcommand `{other}`; expected list, create, info, rename, delete, dump"
        ))),
    }
}

fn list(globals: &Globals, _args: &Args) -> Result<Outcome, CliError> {
    let app_data = globals.app_data_dir();
    let library = open_library(&app_data)?;
    let mut entries: Vec<Value> = Vec::new();
    let mut seen_paths: Vec<PathBuf> = Vec::new();
    for entry in library.newest_first() {
        seen_paths.push(entry.path.clone());
        entries.push(json!({
            "id": entry.id.as_str(),
            "name": entry.name,
            "path": entry.path.to_string_lossy(),
            "updatedAt": entry.updated_at,
            "exists": entry.path.is_dir(),
        }));
    }
    // Bundles filed under <app-data>/projects that the index has not seen yet
    // (e.g. created with --path inside the projects root by another tool).
    let projects_root = crate::engines::projects_root(&app_data);
    if let Ok(read) = std::fs::read_dir(&projects_root) {
        let mut scanned: Vec<PathBuf> = read
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.is_dir() && Bundle::exists(path) && !seen_paths.contains(path))
            .collect();
        scanned.sort();
        for root in scanned {
            if let Ok(bundle) = Bundle::open(&root)
                && let Ok(project) = bundle.load()
            {
                entries.push(json!({
                    "id": project.id.as_str(),
                    "name": project.name,
                    "path": root.to_string_lossy(),
                    "updatedAt": project.updated_at,
                    "exists": true,
                }));
            }
        }
    }

    let human = if entries.is_empty() {
        "No projects yet. Run `screenfast project create <name>` to make one.".to_owned()
    } else {
        entries
            .iter()
            .filter_map(|entry| {
                Some(format!(
                    "{}  {}  {}",
                    entry["id"].as_str()?,
                    entry["name"].as_str()?,
                    entry["path"].as_str()?
                ))
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    Ok(Outcome::new(
        human,
        json!({"projects": entries, "count": entries.len()}),
    ))
}

/// Builds the bundle root for `project create`.
fn create_root(globals: &Globals, name: &str, args: &Args) -> PathBuf {
    if let Some(raw) = args.get("path") {
        let path = PathBuf::from(raw);
        if path.extension().is_some_and(|ext| ext == "ezdit") {
            path
        } else {
            path.join(crate::engines::bundle_folder_name(&Project::blank(
                ezdit_core::ProjectId::from("tmp"),
                name,
            )))
        }
    } else {
        let app_data = globals.app_data_dir();
        crate::engines::default_bundle_path(
            &app_data,
            &Project::blank(ezdit_core::ProjectId::from("tmp"), name),
        )
    }
}

fn create(globals: &Globals, args: &Args) -> Result<Outcome, CliError> {
    args.require_positionals(1, "<name>")?;
    let name = args.positionals.join(" ");
    let name = name.trim();
    if name.is_empty() {
        return Err(usage("project name must not be empty"));
    }
    let mut project = factory::create_empty_project(name);
    if let Some(width) = parse::opt_u32(args, "width")? {
        if width == 0 {
            return Err(usage("--width must be positive"));
        }
        project.canvas.width = width;
    }
    if let Some(height) = parse::opt_u32(args, "height")? {
        if height == 0 {
            return Err(usage("--height must be positive"));
        }
        project.canvas.height = height;
    }
    if let Some(fps) = parse::opt_f64(args, "fps")? {
        if fps <= 0.0 {
            return Err(usage("--fps must be positive"));
        }
        project.canvas.fps = fps;
    }
    let root = create_root(globals, name, args);
    Bundle::create(&root, &project).map_err(|e| match e {
        ezdit_storage::StorageError::AlreadyExists { .. } => error(format!(
            "{} already contains a project; open it instead of creating a new one",
            root.display()
        )),
        other => error(format!("{other}")),
    })?;
    record_in_library(&globals.app_data_dir(), &project, &root);
    Ok(Outcome::new(
        format!("Created project `{}` at {}", project.name, root.display()),
        info_json(&project, &root),
    ))
}

/// Full project summary shared by `info` and mutation results.
#[must_use]
pub(crate) fn info_json(project: &Project, root: &Path) -> Value {
    json!({
        "id": project.id.as_str(),
        "name": project.name,
        "path": root.to_string_lossy(),
        "version": project.version,
        "createdAt": project.created_at,
        "updatedAt": project.updated_at,
        "canvas": {
            "width": project.canvas.width,
            "height": project.canvas.height,
            "fps": project.canvas.fps,
        },
        "background": serde_json::to_value(&project.background).unwrap_or(Value::Null),
        "duration": project.duration(),
        "trackCount": project.tracks.len(),
        "clipCount": clip_count(project),
        "tracks": project.tracks.iter().map(super::track_json).collect::<Vec<_>>(),
        "captions": project.captions.iter().map(|c| serde_json::to_value(c).unwrap_or(Value::Null)).collect::<Vec<_>>(),
        "captionCount": project.captions.len(),
        "zooms": project.zooms.clone().unwrap_or_default().iter().map(|z| serde_json::to_value(z).unwrap_or(Value::Null)).collect::<Vec<_>>(),
        "zoomCount": project.zooms.as_deref().unwrap_or_default().len(),
        "blurs": project.blurs.clone().unwrap_or_default().iter().map(|b| serde_json::to_value(b).unwrap_or(Value::Null)).collect::<Vec<_>>(),
        "blurCount": project.blurs.as_deref().unwrap_or_default().len(),
        "keystrokes": project.keystrokes.clone().unwrap_or_default().iter().map(|k| serde_json::to_value(k).unwrap_or(Value::Null)).collect::<Vec<_>>(),
        "keystrokeCount": project.keystrokes.as_deref().unwrap_or_default().len(),
        "keystrokeStyle": serde_json::to_value(&project.keystroke_style).unwrap_or(Value::Null),
        "assets": project.assets.clone().unwrap_or_default().iter().map(super::asset_json).collect::<Vec<_>>(),
        "assetCount": project.assets.as_deref().unwrap_or_default().len(),
        "extra": project.extra.clone(),
    })
}

fn info(globals: &Globals, _args: &Args) -> Result<Outcome, CliError> {
    let ctx = Ctx::load(globals)?;
    let value = info_json(&ctx.project, &ctx.root);
    let human = format!(
        "{} ({})\n{}x{} @ {:.0}fps · {:.2}s · {} track(s) · {} clip(s) · {} caption(s) · {} zoom(s) · {} blur(s) · {} keystroke(s) · {} asset(s)\n{}",
        ctx.project.name,
        ctx.project.id.as_str(),
        ctx.project.canvas.width,
        ctx.project.canvas.height,
        ctx.project.canvas.fps,
        ctx.project.duration(),
        ctx.project.tracks.len(),
        clip_count(&ctx.project),
        ctx.project.captions.len(),
        ctx.project.zooms.as_deref().unwrap_or_default().len(),
        ctx.project.blurs.as_deref().unwrap_or_default().len(),
        ctx.project.keystrokes.as_deref().unwrap_or_default().len(),
        ctx.project.assets.as_deref().unwrap_or_default().len(),
        ctx.root.display(),
    );
    Ok(Outcome::new(human, value))
}

fn rename(globals: &Globals, args: &Args) -> Result<Outcome, CliError> {
    args.require_positionals(1, "<new-name>")?;
    let new_name = args.positionals.join(" ").trim().to_owned();
    if new_name.is_empty() {
        return Err(usage("project name must not be empty"));
    }
    let mut ctx = Ctx::load(globals)?;
    ctx.project.name.clone_from(&new_name);
    ctx.project.updated_at = ezdit_model::now_iso8601();
    let root = ctx.root.clone();
    let project = ctx.project.clone();
    ctx.save(project)?;
    // Keep the library search name in sync (folder name intentionally unchanged).
    if let Ok(mut library) = LibraryStore::open(&globals.app_data_dir()) {
        library.record_saved(&ctx.project, &root, None);
        let _ = library.save();
    }
    Ok(Outcome::new(
        format!("Renamed project to `{new_name}`"),
        info_json(&ctx.project, &root),
    ))
}

fn delete(globals: &Globals, args: &Args) -> Result<Outcome, CliError> {
    if !args.has("yes") {
        return Err(usage(
            "deleting a project needs --yes to confirm; run `screenfast project delete <project> --yes`",
        ));
    }
    let reference = if args.positionals.is_empty() {
        globals.project.clone().ok_or_else(|| {
            usage("<project> is required; run `screenfast project delete <project> --yes`")
        })?
    } else {
        args.positionals.join(" ")
    };
    let app_data = globals.app_data_dir();
    let root = super::resolve_project_root(&app_data, Some(&reference))?;
    let id = Bundle::open(&root)
        .and_then(|bundle| bundle.load())
        .map(|project| project.id)
        .ok();
    delete_bundle(&root).map_err(|e| error(format!("{e}")))?;
    if let Ok(mut library) = LibraryStore::open(&app_data)
        && let Some(pid) = id.clone()
    {
        library.remove(&pid);
        let _ = library.save();
    }
    Ok(Outcome::new(
        format!("Deleted project at {}", root.display()),
        json!({"deleted": true, "path": root.to_string_lossy(), "id": id.map(|v| v.as_str().to_owned())}),
    ))
}

fn dump(globals: &Globals, _args: &Args) -> Result<Outcome, CliError> {
    let ctx = Ctx::load(globals)?;
    let value = serde_json::to_value(&ctx.project)
        .map_err(|e| error(format!("could not serialise the project: {e}")))?;
    let human = serde_json::to_string_pretty(&value).unwrap_or_default();
    Ok(Outcome::new(human, value))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::run_cli;

    fn tokens(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn create_info_rename_dump_delete_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let app_data = dir.path().join("appdata");

        let created = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            app_data.to_str().unwrap(),
            "--json",
            "project",
            "create",
            "Demo",
        ]));
        assert_eq!(created.code, 0, "{}", created.stderr);
        let created_json: Value = serde_json::from_str(&created.stdout).unwrap();
        let root = created_json["path"].as_str().unwrap().to_owned();
        assert!(Path::new(&root).join("project.json").is_file());

        let by_path = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            app_data.to_str().unwrap(),
            "--project",
            &root,
            "--json",
            "project",
            "info",
        ]));
        assert_eq!(by_path.code, 0, "{}", by_path.stderr);
        let by_path_json: Value = serde_json::from_str(&by_path.stdout).unwrap();
        assert_eq!(by_path_json["name"], "Demo");
        assert_eq!(by_path_json["clipCount"], 0);

        let by_name = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            app_data.to_str().unwrap(),
            "--project",
            "Demo",
            "--json",
            "project",
            "info",
        ]));
        assert_eq!(by_name.code, 0, "{}", by_name.stderr);

        let list = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            app_data.to_str().unwrap(),
            "--json",
            "project",
            "list",
        ]));
        assert_eq!(list.code, 0);
        let list_json: Value = serde_json::from_str(&list.stdout).unwrap();
        assert_eq!(list_json["count"], 1);

        let renamed = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            app_data.to_str().unwrap(),
            "--project",
            &root,
            "--json",
            "project",
            "rename",
            "Demo Two",
        ]));
        assert_eq!(renamed.code, 0, "{}", renamed.stderr);
        let renamed_json: Value = serde_json::from_str(&renamed.stdout).unwrap();
        assert_eq!(renamed_json["name"], "Demo Two");

        let dump = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            app_data.to_str().unwrap(),
            "--project",
            &root,
            "--json",
            "project",
            "dump",
        ]));
        assert_eq!(dump.code, 0);
        let dump_json: Value = serde_json::from_str(&dump.stdout).unwrap();
        assert_eq!(dump_json["name"], "Demo Two");

        // Delete without --yes is a usage error and keeps the bundle.
        let refused = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            app_data.to_str().unwrap(),
            "project",
            "delete",
            &root,
        ]));
        assert_eq!(refused.code, 2);
        assert!(Path::new(&root).exists());

        let deleted = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            app_data.to_str().unwrap(),
            "--json",
            "project",
            "delete",
            &root,
            "--yes",
        ]));
        assert_eq!(deleted.code, 0, "{}", deleted.stderr);
        assert!(!Path::new(&root).exists());
    }

    #[test]
    fn create_honours_canvas_flags_and_refuses_duplicates() {
        let dir = tempfile::tempdir().unwrap();
        let args = [
            "screenfast",
            "--app-data",
            dir.path().to_str().unwrap(),
            "--json",
            "project",
            "create",
            "Sized",
            "--width",
            "1080",
            "--height",
            "1920",
            "--fps",
            "30",
        ];
        let first = run_cli(&tokens(&args));
        assert_eq!(first.code, 0, "{}", first.stderr);
        let json: Value = serde_json::from_str(&first.stdout).unwrap();
        assert_eq!(json["canvas"]["width"], 1080);
        assert_eq!(json["canvas"]["height"], 1920);

        let second = run_cli(&tokens(&args));
        assert_eq!(second.code, 1);
    }
}
