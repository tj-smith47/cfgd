//! The alias pass reads the config document `CFGD_CONFIG` or `CFGD_CONFIG_DIR`
//! names, the one clap settles `--config` on.
//!
//! Both variables reach clap through the process environment, which an
//! in-process test may not write, so the binary carries them here.

mod cfgd_binary;
use cfgd_binary::cfgd_bin;

#[test]
fn an_alias_expands_from_the_document_a_config_variable_names() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("cfgd.yaml");
    std::fs::write(
        &config,
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: x\nspec:\n  profile: aliased\n  aliases:\n    xonly: config get profile\n",
    )
    .unwrap();

    for (var, value) in [
        (cfgd_core::CFGD_CONFIG_ENV, config.as_os_str()),
        (cfgd_core::CFGD_CONFIG_DIR_ENV, dir.path().as_os_str()),
    ] {
        let out = cfgd_bin()
            .unwrap()
            .env(var, value)
            .arg("xonly")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success() && stdout.lines().any(|line| line.trim() == "aliased"),
            "{var}: the alias declared only in the document it names did not run:\n\
             stdout: {stdout}\nstderr: {stderr}"
        );
    }
}
