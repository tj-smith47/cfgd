//! `cfgd init` writes the global `--theme` into the config it scaffolds,
//! wherever on the command line the flag sits, and leaves an exported
//! `CFGD_THEME` to theme the run alone.

use assert_cmd::prelude::*;

mod cfgd_binary;
use cfgd_binary::cfgd_bin;

fn written_theme(args: &[&str], env_theme: Option<&str>) -> String {
    let tmp = tempfile::tempdir().unwrap();
    let dest = tmp.path().join("dest");
    let dest_str = dest.display().to_string();
    let argv: Vec<&str> = args
        .iter()
        .map(|a| if *a == "DEST" { dest_str.as_str() } else { a })
        .collect();
    let mut cmd = cfgd_bin().unwrap();
    cmd.args(&argv);
    if let Some(theme) = env_theme {
        cmd.env(cfgd_core::CFGD_THEME_ENV, theme);
    }
    cmd.assert().success();
    let written = std::fs::read_to_string(dest.join("cfgd.yaml")).unwrap();
    let doc: serde_yaml::Value = serde_yaml::from_str(&written).unwrap();
    let theme = &doc["spec"]["output"]["theme"];
    theme
        .as_str()
        .or_else(|| theme["name"].as_str())
        .unwrap_or_else(|| panic!("no theme name in {written}"))
        .to_string()
}

#[test]
fn init_writes_the_theme_flag_on_either_side_of_the_subcommand() {
    assert_eq!(
        written_theme(&["init", "DEST", "--theme", "nord"], None),
        "nord"
    );
    assert_eq!(
        written_theme(&["--theme", "nord", "init", "DEST"], None),
        "nord"
    );
}

#[test]
fn init_leaves_an_exported_cfgd_theme_out_of_the_config() {
    assert_eq!(written_theme(&["init", "DEST"], Some("nord")), "default");
}
