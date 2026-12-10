//! The app's throwaway `GnuPG` home (`scripts/dev-app.sh` sets `GNUPGHOME` to it), never the
//! user's: a kept [`TestHome`](hermod_gpg::testing::TestHome), so its pinentry never shows a
//! dialog and roots cannot be marked trusted. It holds Alice's secret key, Bob's public key and,
//! with gpgsm, the fictional S/MIME test root (trusted) and intermediate of `hermod-gpg`'s
//! fixtures. Running it again changes nothing.

use crate::Result;
use crate::say;
use hermod_gpg::{CryptoBackend, GpgBackend, GpgsmBackend};
use hermod_testkit::gnupg::GnupgHome;
use std::path::Path;

const ROOT: &[u8] = include_bytes!("../../../../gpg/tests/fixtures/smime/root.pem");
const INTERMEDIATE: &[u8] = include_bytes!("../../../../gpg/tests/fixtures/smime/intermediate.pem");

pub(crate) async fn prepare(home: &Path, state: &Path) -> Result<()> {
    let kept = GnupgHome::kept_at(home).ok_or("gpg is not installed")?;
    let openpgp = GpgBackend::discover(Some(kept.gpg_binary()), Some(home.to_path_buf()))?;
    for file in ["alice-secret.asc", "bob-public.asc"] {
        let keys = std::fs::read(state.join(file))
            .map_err(|error| format!("{file}: {error} (seed the servers first)"))?;
        openpgp.import(&keys).await?;
    }
    match GpgsmBackend::discover(None, Some(home.to_path_buf())) {
        Ok(smime) => {
            let root = smime.import(ROOT).await?;
            let fingerprint = root.fingerprints.first().ok_or("no S/MIME root imported")?;
            std::fs::write(home.join("trustlist.txt"), format!("{fingerprint} S\n"))?;
            smime.import(INTERMEDIATE).await?;
        }
        Err(error) => say(&format!("no S/MIME test root ({error})")),
    }
    // Dropping the home stops its daemons; the directory stays.
    drop(kept);
    Ok(())
}
