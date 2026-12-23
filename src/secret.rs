//! Secrets : des fichiers sur le serveur, des variables en local.

use std::io::ErrorKind;
use std::path::Path;

use anyhow::{Context, Result};

/// Dossier que l'agent de déploiement monte dans chaque conteneur.
const FOLDER: &str = "/run/secrets";

/// Lit `/run/secrets/<name>`, ou à défaut la variable du même nom. `None` si rien n'est réglé.
pub fn secret(name: &str) -> Result<Option<String>> {
    read(Path::new(FOLDER), name, std::env::var(name).ok())
}

/// Vrai dans un conteneur lancé par l'agent, quel que soit le réglage de l'app.
pub(crate) fn on_server() -> bool {
    Path::new(FOLDER).is_dir()
}

fn read(folder: &Path, name: &str, variable: Option<String>) -> Result<Option<String>> {
    let value = match std::fs::read_to_string(folder.join(name)) {
        Ok(text) => Some(text.strip_suffix('\n').unwrap_or(&text).to_owned()),
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => variable,
        // Un fichier présent mais illisible ne doit pas passer pour un secret absent.
        Err(error) => return Err(error).with_context(|| format!("lecture du secret {name}")),
    };
    Ok(value.filter(|value| !value.is_empty()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_wins_over_the_variable() {
        let folder = std::env::temp_dir().join(format!("auth-kit-{}", std::process::id()));
        std::fs::create_dir_all(folder.join("DOSSIER")).unwrap();
        std::fs::write(folder.join("CLE"), " a b \n").unwrap();
        std::fs::write(folder.join("VIDE"), "").unwrap();
        let variable = || Some("variable".to_owned());
        assert_eq!(read(&folder, "CLE", variable()).unwrap().as_deref(), Some(" a b "));
        assert_eq!(read(&folder, "ABSENT", variable()).unwrap().as_deref(), Some("variable"));
        assert_eq!(read(&folder, "ABSENT", None).unwrap(), None);
        assert_eq!(read(&folder, "VIDE", variable()).unwrap(), None);
        assert!(read(&folder, "DOSSIER", variable()).is_err());
        std::fs::remove_dir_all(folder).unwrap();
    }
}
