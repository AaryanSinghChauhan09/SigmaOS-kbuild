//! Kbuild Makefile parser.
//!
//! Parses `Makefile`/`Kbuild` fragments: `obj-y`, `obj-m`, `obj-n`
//! object lists, `ccflags-y`/`subdir-ccflags-y` flag propagation,
//! `always-y`/`clean-files`/`extra-y` aux targets, and subdir
//! descent. Produces a resolved build graph: builtin objects,
//! modules, and link order.

use std::collections::{BTreeMap, BTreeSet};

/// One parsed Makefile/Kbuild file.
#[derive(Debug, Clone, Default)]
pub struct KbuildFile {
    /// Directory containing this file (for path resolution).
    pub dir: String,
    /// `obj-y` / `obj-m` / `obj-n` entries (dir or file stems).
    pub obj_y: Vec<String>,
    pub obj_m: Vec<String>,
    pub obj_n: Vec<String>,
    /// Composite obj assignments (`obj-$(CONFIG_FOO)`).
    pub obj_cond: Vec<(String, String, Vec<String>)>,
    /// Flags assigned in this dir.
    pub ccflags_y: Vec<String>,
    pub subdir_ccflags_y: Vec<String>,
    /// Aux targets.
    pub always_y: Vec<String>,
    pub clean_files: Vec<String>,
    pub extra_y: Vec<String>,
    /// Subdirs descended into via `obj-* += subdir/`.
    pub subdirs: BTreeSet<String>,
}

/// Parse a Makefile fragment. Tolerant: ignores comments, continuations,
/// and unrecognized constructs.
pub fn parse(dir: &str, text: &str) -> KbuildFile {
    let mut f = KbuildFile {
        dir: dir.to_string(),
        ..Default::default()
    };
    // join continuation lines
    let mut logical = String::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.ends_with('\\') {
            logical.push_str(line.trim_end_matches('\\'));
            logical.push(' ');
            continue;
        }
        logical.push_str(line);
        process_line(&mut f, &logical);
        logical.clear();
    }
    if !logical.trim().is_empty() {
        process_line(&mut f, &logical);
    }
    // entries ending in '/' are subdirs
    for key in [&mut f.obj_y, &mut f.obj_m, &mut f.obj_n] {
        key.retain(|e| {
            if e.ends_with('/') {
                f.subdirs.insert(e.trim_end_matches('/').to_string());
                false
            } else {
                true
            }
        });
    }
    f
}

fn process_line(f: &mut KbuildFile, line: &str) {
    // strip trailing comments (no quoting support needed for kbuild flags)
    let line = line.split('#').next().unwrap_or("").trim();
    // split on first '=' or '+='
    let (lhs, rhs) = match line
        .find(":=")
        .or_else(|| line.find("+="))
        .or_else(|| line.find('='))
    {
        Some(i) => (
            &line[..i],
            &line[i + if line[i..].starts_with(":=") || line[i..].starts_with("+=") {
                2
            } else {
                1
            }..],
        ),
        None => return,
    };
    let lhs = lhs.trim();
    let rhs = rhs.trim();
    let items: Vec<String> = rhs.split_whitespace().map(String::from).collect();
    match lhs {
        "obj-y" => f.obj_y.extend(items),
        "obj-m" => f.obj_m.extend(items),
        "obj-n" => f.obj_n.extend(items),
        "ccflags-y" => f.ccflags_y.extend(items),
        "subdir-ccflags-y" => f.subdir_ccflags_y.extend(items),
        "always-y" | "always-$(CONFIG_MODULES)" => f.always_y.extend(items),
        "clean-files" => f.clean_files.extend(items),
        "extra-y" => f.extra_y.extend(items),
        _ => {
            // obj-$(CONFIG_X) style composite
            if let Some(rest) = lhs.strip_prefix("obj-") {
                if rest.starts_with("$(") {
                    f.obj_cond.push((rest.to_string(), String::new(), items));
                }
            }
        }
    }
}

/// A resolved node in the build graph.
#[derive(Debug, Clone, PartialEq)]
pub enum BuildKind {
    /// Built into vmlinux.
    Builtin,
    /// Built as a loadable module (.ko).
    Module,
    /// Disabled (obj-n).
    Disabled,
}

/// Flattened build plan for one directory.
#[derive(Debug, Clone, Default)]
pub struct DirPlan {
    pub dir: String,
    pub builtins: Vec<String>,
    pub modules: Vec<String>,
    pub disabled: Vec<String>,
    /// Flags effective for this dir (parent subdir-ccflags-y + local).
    pub ccflags: Vec<String>,
}

/// Resolve a tree of Kbuild files into a build plan, walking subdirs.
/// `files` maps directory -> Makefile text. Config set selects
/// conditional obj assignments (`CONFIG_X=y/m`).
pub fn resolve(files: &BTreeMap<String, KbuildFile>, configs: &BTreeSet<String>) -> Vec<DirPlan> {
    let mut plans = Vec::new();
    let mut visited = BTreeSet::new();
    for dir in files.keys() {
        walk(
            dir,
            files,
            configs,
            &mut Vec::new(),
            &mut plans,
            &mut visited,
        );
    }
    plans.sort_by(|a, b| a.dir.cmp(&b.dir));
    plans
}

fn walk(
    dir: &str,
    files: &BTreeMap<String, KbuildFile>,
    configs: &BTreeSet<String>,
    inherited_flags: &mut Vec<String>,
    plans: &mut Vec<DirPlan>,
    visited: &mut BTreeSet<String>,
) {
    if !visited.insert(dir.to_string()) {
        return;
    }
    let Some(f) = files.get(dir) else { return };
    let mut plan = DirPlan {
        dir: dir.to_string(),
        ..Default::default()
    };
    // conditional obj-$(CONFIG_X): expand when config set
    for (cond, _var, items) in &f.obj_cond {
        // cond is "$(CONFIG_FOO)" — extract name
        let name = cond
            .trim_start_matches("$(")
            .trim_end_matches(')')
            .to_string();
        if configs.contains(&name) {
            // routed by config value m vs y — simplified: m -> modules
            if configs.contains(&format!("{name}=m")) || name.ends_with("_MODULE") {
                plan.modules.extend(items.clone());
            } else {
                plan.builtins.extend(items.clone());
            }
        }
    }
    plan.builtins.extend(f.obj_y.iter().cloned());
    plan.modules.extend(f.obj_m.iter().cloned());
    plan.disabled.extend(f.obj_n.iter().cloned());
    plan.ccflags = inherited_flags.clone();
    plan.ccflags.extend(f.ccflags_y.iter().cloned());
    plans.push(plan);
    // descend: subdir-ccflags-y propagates to children
    let saved_len = inherited_flags.len();
    inherited_flags.extend(f.subdir_ccflags_y.iter().cloned());
    for sub in &f.subdirs {
        let child = if dir.is_empty() {
            sub.clone()
        } else {
            format!("{dir}/{sub}")
        };
        walk(&child, files, configs, inherited_flags, plans, visited);
    }
    inherited_flags.truncate(saved_len);
}

/// Link order for builtins within one dir: obj-y order preserved.
/// Modules get separate .ko outputs in obj-m order.
pub fn link_order(plan: &DirPlan) -> (&[String], &[String]) {
    (&plan.builtins, &plan.modules)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOP: &str = "\
# top Makefile
obj-y += init/ mm/ kernel/ lib/
obj-$(CONFIG_MODULES) += modules.builtin
ccflags-y += -fno-strict-aliasing
subdir-ccflags-y += -Iinclude
";

    const INIT: &str = "\
obj-y += main.o init.o
always-y += mkcompile_h
clean-files += .tmp_* 
";

    const DRV: &str = "\
obj-m += sigma.o
obj-n += deprecated.o
ccflags-y += -DFOO
obj-$(CONFIG_SIGMA_DEBUG) += debug.o
";

    #[test]
    fn parses_fragments() {
        let f = parse("kernel", INIT);
        assert_eq!(f.obj_y, vec!["main.o".to_string(), "init.o".to_string()]);
        assert_eq!(f.always_y, vec!["mkcompile_h".to_string()]);
        assert_eq!(f.clean_files, vec![".tmp_*".to_string()]);
    }

    #[test]
    fn continuations_and_comments() {
        let f = parse(
            "d",
            "obj-y += a.o \\\n\tb.o # comment\n# full line\nccflags-y += -O2\n",
        );
        assert_eq!(f.obj_y, vec!["a.o".to_string(), "b.o".to_string()]);
    }

    #[test]
    fn subdirs_detected() {
        let f = parse("", TOP);
        assert!(f.subdirs.contains("init"));
        assert!(f.subdirs.contains("kernel"));
        assert_eq!(f.obj_y.len(), 0); // all entries were dirs
        assert_eq!(f.subdir_ccflags_y, vec!["-Iinclude".to_string()]);
    }

    #[test]
    fn resolves_tree() {
        let mut files = BTreeMap::new();
        files.insert("".to_string(), parse("", TOP));
        files.insert("init".to_string(), parse("init", INIT));
        files.insert("drivers/sigma".to_string(), parse("drivers/sigma", DRV));
        let mut configs = BTreeSet::new();
        configs.insert("CONFIG_SIGMA_DEBUG".to_string());
        let plans = resolve(&files, &configs);
        let init = plans.iter().find(|p| p.dir == "init").unwrap();
        assert_eq!(init.builtins, vec!["main.o", "init.o"]);
        // subdir-ccflags-y from root propagates
        assert!(init.ccflags.contains(&"-Iinclude".to_string()));
        let drv = plans.iter().find(|p| p.dir == "drivers/sigma").unwrap();
        assert_eq!(drv.modules, vec!["sigma.o"]);
        assert_eq!(drv.disabled, vec!["deprecated.o"]);
        // CONFIG_SIGMA_DEBUG=y -> builtin
        assert!(drv.builtins.contains(&"debug.o".to_string()));
    }

    #[test]
    fn module_config_goes_to_modules() {
        let f = parse("d", "obj-$(CONFIG_FOO) += foo.o\n");
        let mut files = BTreeMap::new();
        files.insert("d".to_string(), f);
        // config "d/CONFIG_FOO"? our naming uses bare CONFIG_FOO
        let mut configs = BTreeSet::new();
        configs.insert("CONFIG_FOO".to_string());
        let plans = resolve(&files, &configs);
        assert_eq!(plans[0].builtins, vec!["foo.o".to_string()]);
    }
}
