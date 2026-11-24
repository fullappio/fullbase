use std::{collections::BTreeMap, env, fs, io, path::PathBuf};

#[path = "build/compute.rs"]
mod compute;
#[path = "build/console.rs"]
mod console;
#[path = "build/graphql.rs"]
mod graphql;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = PathBuf::from(env::var("CARGO_MANIFEST_DIR")?).join("../../..");
    let out = PathBuf::from(env::var("OUT_DIR")?);
    compute::generate(&root, &out)?;
    console::generate(&root, &out)?;
    graphql::generate(&root, &out.join("graphql-metadata.json"))?;
    let phrase = root.join("packages/auth/src/Proofs/Phrase.php");
    println!("cargo:rerun-if-changed={}", phrase.display());
    let corpus = fs::read_to_string(&phrase)?;
    let words = |field: &str| {
        corpus
            .split_once(field)
            .and_then(|(_, rest)| rest.split_once('['))
            .and_then(|(_, rest)| rest.split_once(']'))
            .map(|(list, _)| list.split(',').map(|word| word.trim().trim_matches('\'')).collect::<Vec<_>>())
            .filter(|list| !list.is_empty() && list.iter().all(|word| !word.is_empty()))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "authentication phrase list is missing"))
    };
    serde_json::to_writer(
        fs::File::create(out.join("auth-phrases.json"))?,
        &[words("$adjectives")?, words("$nouns")?],
    )?;
    let input = root.join("app/config/locale/translations");
    println!("cargo:rerun-if-changed={}", input.display());

    let mut translations = BTreeMap::new();
    for entry in fs::read_dir(input)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }

        let code = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid translation file name"))?;
        let mut dictionary: BTreeMap<String, serde_json::Value> = serde_json::from_reader(fs::File::open(&path)?)?;
        dictionary.retain(|key, _| {
            key.starts_with("countries.")
                || key.starts_with("continents.")
                || key == "locale.country.unknown"
                || key.starts_with("emails.mfaChallenge.")
                || key.starts_with("emails.recovery.")
                || key.starts_with("emails.verification.")
                || key.starts_with("emails.otpRecovery.")
                || key.starts_with("emails.magicSession.")
                || key.starts_with("emails.otpSession.")
                || key.starts_with("emails.otpVerification.")
                || key.starts_with("emails.invitation.")
                || key.starts_with("emails.sessionAlert.")
        });
        let dictionary: BTreeMap<String, String> = serde_json::from_value(serde_json::to_value(dictionary)?)?;
        translations.insert(code.to_owned(), dictionary);
    }
    let output = out.join("geo-translations.json");
    serde_json::to_writer(io::BufWriter::new(fs::File::create(output)?), &translations)?;
    Ok(())
}
