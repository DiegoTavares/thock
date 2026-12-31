//! `thock::ReceiveVault`: a computer that waits to be handed a vault (spec
//! `thock/specs/v65-vault-owner.md` §11.1). It shows a link, and the vault's
//! owner calls it. From the first call on it is an editing computer like any
//! other, except that its owner is the one that calls.

use super::*;
use crate::computer_link::{
    Calling, PROTOCOL, Refusal, accept_call, constant_time_eq, is_caller_near,
};
use crate::computer_service::COMPUTERS_FILE;
use crate::computer_service::moving::own_addresses;

/// A computer that waits for its first call.
pub struct Receiving {
    /// For the person to paste on the computer that owns the vault.
    pub invite: ComputerInvite,
    /// Resolves once an owner has called. The folder is a copy of its vault
    /// then, which still has to be opened. Dropping it ends the waiting.
    pub received: Task<Result<Joined>>,
}

/// Waits in the empty `folder` for the owner of a vault.
pub fn receive(
    folder: PathBuf,
    own_name: String,
    fs: Arc<dyn Fs>,
    cx: &mut App,
) -> Task<Result<Receiving>> {
    cx.spawn(async move |cx| {
        ensure!(
            cx.update(|cx| computer_service::is_switched_on(cx)),
            "Other computers are switched off in the settings."
        );
        check_is_free(&fs, &folder).await?;
        let answering = Answering::new()?;
        let port = answering.port;
        let addresses = smol::unblock(move || own_addresses(port)).await;
        ensure!(
            !addresses.is_empty(),
            "This computer has no address on a network."
        );
        let invite = ComputerInvite {
            name: own_name,
            port,
            addresses,
            fingerprint: answering.identity.fingerprint().to_string(),
            code: Secret::new_code(),
        };
        let code = invite.code.clone();
        let received =
            cx.spawn(async move |cx| wait_for_call(answering, code, fs, folder, cx).await);
        Ok(Receiving { invite, received })
    })
}

async fn check_is_free(fs: &Arc<dyn Fs>, folder: &Path) -> Result<()> {
    ensure!(
        held_vault(fs, folder).await?.is_none(),
        "There is a vault in this folder. Choose an empty one."
    );
    Ok(())
}

async fn wait_for_call(
    answering: Answering,
    code: Secret,
    fs: Arc<dyn Fs>,
    folder: PathBuf,
    cx: &mut AsyncApp,
) -> Result<Joined> {
    let tls = answering.identity.server_config()?;
    let executor = cx.background_executor().clone();
    loop {
        let socket = match answering.listener.accept().await {
            Ok((_, caller)) if !is_caller_near(&answering.bind, caller.ip()) => continue,
            Ok((socket, _)) => socket,
            Err(error) => {
                log::warn!("Thock: couldn't take a call: {error}");
                executor.timer(Duration::from_secs(1)).await;
                continue;
            }
        };
        // One caller at a time: only one knows the code.
        let (mut channel, first) = match accept_call(socket, tls.clone(), &executor).await {
            Ok(call) => call,
            Err(error) => {
                log::debug!("Thock: a call failed: {error:#}");
                continue;
            }
        };
        let refusal = |code, sentence: String| Refusal { code, sentence };
        let is_right = first
            .code
            .as_ref()
            .is_some_and(|given| constant_time_eq(given.as_str(), code.as_str()));
        if !is_right {
            let sentence = "This link isn't the one that is shown there now.".to_string();
            let refusal = refusal(RefusalCode::WrongCode, sentence);
            channel.refuse(refusal).await.log_err();
            continue;
        }
        channel.proven();
        if first.protocol != Some(PROTOCOL) {
            let sentence = "The two computers have different versions of Thock. Update Thock on \
                            both."
                .to_string();
            let refusal = refusal(RefusalCode::Protocol, sentence);
            channel.refuse(refusal).await.log_err();
            continue;
        }
        let Ok(Message::Calling(calling)) = first.message() else {
            continue;
        };
        let owner = calling.owner.clone();
        // The link is used up from here on, whatever comes of it.
        if let Err(error) = begin_copy(&answering, calling, &fs, &folder, cx).await {
            let sentence = format!("The vault can't be kept there: {error:#}");
            let refusal = refusal(RefusalCode::NotReady, sentence);
            channel.refuse(refusal).await.log_err();
            return Err(error);
        }
        // If this gets lost, the owner calls again and is answered by the copy.
        let answered = async {
            channel.send(&Message::Kept).await?;
            channel.finish().await
        };
        answered.await.log_err();
        return Ok(Joined { folder, owner });
    }
}

async fn begin_copy(
    answering: &Answering,
    calling: Calling,
    fs: &Arc<dyn Fs>,
    folder: &Path,
    cx: &mut AsyncApp,
) -> Result<()> {
    // Waiting can take a while, in which the folder was free to be used.
    check_is_free(fs, folder).await?;
    fs.create_dir(&folder.join(".thock/sync"))
        .await
        .context("making the vault's folder")?;
    answering.keep(fs, folder, cx).await?;
    let paired = Paired {
        contact: OwnerContact {
            name: calling.owner,
            fingerprint: String::new(),
            port: 0,
            addresses: Vec::new(),
            added: Vec::new(),
        },
        secret: calling.secret,
        vault_id: calling.vault_id,
        name: calling.name,
    };
    let made = make_copy(fs, folder, paired, true, cx).await;
    if made.is_err() {
        taking::remove_file(fs, &folder.join(COMPUTERS_FILE))
            .await
            .log_err();
    }
    made
}
