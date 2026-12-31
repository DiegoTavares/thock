//! The Thock Agent on an editing computer, end to end: an owner and copies of
//! its vault over a loopback socket, and a stand-in for the Thock Plus server
//! that answers as `thock/services/plus/agent_credentials.go` does.

use super::*;
use crate::chat_panel::tests::Chat;
use crate::computer_link::tests::wait_until;
use crate::computer_service::tests::TestKeychain;
use crate::computer_service::{
    AgentAccess, COMPUTERS_FILE, ComputerService, ComputersConfig, service_for_project,
};
use crate::copy_modals;
use crate::editor_sync::EditorSync;
use crate::editor_sync::tests::{Cable, Copy, LAPTOP, new_invite};
use crate::owner_sync::tests::Home;
use crate::vault_role::{self, VaultRole};
use crate::vault_sync::tests::{StubServer, stub_http};
use gpui::{Entity, TestAppContext};
use project::Project;
use serde_json::json;
use std::sync::Mutex;

const PLUS_URL: &str = "https://plus.thethock.com/credential";

pub(crate) fn plus_credential() -> String {
    format!("tpk_{}", "ab".repeat(32))
}

// --- the server ---

struct StubAgent {
    id: String,
    name: String,
    credential: String,
    /// The credential is dead and the gateway key isn't: it is still listed.
    is_half_ended: bool,
}

/// The routes of agent credentials, and the entitlement.
#[derive(Default)]
pub(crate) struct StubAgents {
    agents: Vec<StubAgent>,
    made: usize,
    /// Every request that carried a credential, with it.
    asked: Vec<(String, String)>,
    /// So many of the next answers to a creation are lost on the way.
    lost_answers: usize,
    /// So many of the next ends leave the gateway key: `502`.
    pub half_ends: usize,
    /// What the next creation hands out instead of a credential.
    malformed: Option<String>,
    pub is_out_of_reach: bool,
    /// The hash of the account's one credential. Until a test sets it, or an
    /// app rotates, any `tpk_` passes for it.
    pub account: Option<String>,
    /// Those of the accounts that a person gave up by connecting again.
    given_up: Vec<String>,
    /// Answers as a server from before the rotation route.
    pub is_old: bool,
    /// So many of the next rotations are done without the answer arriving.
    pub lost_rotations: usize,
}

impl StubAgents {
    /// `POST /v1/credential/rotate`, as `handleCredentialRotate` in
    /// `thock/services/plus/main.go` answers.
    fn rotate(&mut self, bearer: &str, body: &[u8]) -> Result<(u16, String)> {
        let body: serde_json::Value = serde_json::from_slice(body).unwrap_or_default();
        let Some(hash) = body["new_credential_hash"]
            .as_str()
            .filter(|hash| crate::computer_link::is_lower_hex(hash, 64))
        else {
            return Ok(refusal(
                400,
                "",
                "new_credential_hash must be 64 lower-case hex characters.",
            ));
        };
        let hash_of = |text: &str| thock_sync_core::content_hash(text.as_bytes());
        if self
            .agents
            .iter()
            .any(|agent| hash_of(&agent.credential) == hash)
        {
            return Ok(refusal(
                409,
                "credential_in_use",
                "That credential can't be used.",
            ));
        }
        let current = hash_of(bearer);
        match self.given_up.iter_mut().find(|known| **known == current) {
            Some(known) => *known = hash.to_string(),
            None => self.account = Some(hash.to_string()),
        }
        if self.lost_rotations > 0 {
            self.lost_rotations -= 1;
            bail!("the answer was lost");
        }
        Ok((204, String::new()))
    }

    /// `POST /v1/connect`: always a new account, and the one before stays.
    pub fn connect_again(&mut self, credential: &str) {
        let hash = thock_sync_core::content_hash(credential.as_bytes());
        self.given_up.extend(self.account.replace(hash));
    }

    pub fn asked_with(&self, credential: &str) -> Vec<String> {
        let asked = self.asked.iter().filter(|(_, bearer)| bearer == credential);
        asked.map(|(request, _)| request.clone()).collect()
    }

    pub fn names(&self) -> Vec<&str> {
        self.agents
            .iter()
            .map(|agent| agent.name.as_str())
            .collect()
    }

    fn end(&mut self, index: usize) -> (u16, String) {
        if self.half_ends > 0 {
            self.half_ends -= 1;
            self.agents[index].is_half_ended = true;
            return refusal(502, "upstream", "Couldn't fully turn the Thock Agent off.");
        }
        self.agents.remove(index);
        (204, String::new())
    }

    /// `None` for the routes of others. An error is a lost connection.
    pub fn handle(
        &mut self,
        method: &str,
        route: &str,
        bearer: &str,
        body: &[u8],
    ) -> Result<Option<(u16, String)>> {
        if !bearer.is_empty() {
            self.asked
                .push((format!("{method} {route}"), bearer.to_string()));
        }
        let is_rotation = route == "/v1/credential/rotate";
        if is_rotation && self.is_old {
            return Ok(Some((404, "404 page not found\n".to_string())));
        }
        let hash = thock_sync_core::content_hash(bearer.as_bytes());
        if bearer.starts_with("tpk_")
            && self.account.as_ref().is_some_and(|known| *known != hash)
            && !self.given_up.contains(&hash)
        {
            ensure!(!self.is_out_of_reach, "out of reach");
            return Ok(Some(refusal(
                401,
                "unauthorized",
                "Your Thock Plus connection isn't recognized.",
            )));
        }
        if is_rotation {
            ensure!(!self.is_out_of_reach, "out of reach");
            return self.rotate(bearer, body).map(Some);
        }
        let rest = route.strip_prefix("/v1/agent-credentials");
        if (method, route) == ("POST", "/v1/disconnect") {
            ensure!(!self.is_out_of_reach, "out of reach");
            self.agents.clear();
            return Ok(Some((204, String::new())));
        }
        if rest.is_none() && route != "/v1/entitlement" {
            return Ok(None);
        }
        ensure!(!self.is_out_of_reach, "out of reach");
        let is_plus = bearer.starts_with("tpk_");
        let own = self
            .agents
            .iter()
            .position(|agent| agent.credential == bearer && !agent.is_half_ended);
        let gone = || {
            refusal(
                401,
                "unauthorized",
                "This computer can't use the Thock Agent anymore.",
            )
        };
        let list = |agent: &StubAgent| {
            json!({
                "id": agent.id, "name": agent.name, "created_at": "2026-12-30T10:00:00Z",
                "last_used_at": null,
            })
        };
        Ok(Some(match (method, rest) {
            ("GET", None) => {
                let key = match own {
                    Some(index) => format!("key-of-{}", self.agents[index].id),
                    None if is_plus => "key-of-the-owner".to_string(),
                    None => return Ok(Some(gone())),
                };
                let entitlement = json!({
                    "user_id": "u1", "status": "active", "plan_id": "plus",
                    "plan_name": "Thock Plus", "allowance_units": 100, "remaining_units": 100,
                    "gateway": {
                        "provider": "openrouter", "api_key": key, "models": { "default": "m" },
                    },
                });
                (200, entitlement.to_string())
            }
            ("DELETE", Some("/me")) => match own {
                Some(index) => self.end(index),
                None => gone(),
            },
            _ if !is_plus => gone(),
            ("POST", Some("")) => {
                let body: serde_json::Value = serde_json::from_slice(body)?;
                let name = body["name"].as_str().unwrap().trim().to_string();
                if self.agents.len() >= 16 {
                    return Ok(Some(refusal(409, "too_many_agents", "Too many computers.")));
                }
                self.made += 1;
                let agent = StubAgent {
                    id: format!("{:016x}", self.made),
                    name,
                    credential: format!("tpa_{:064x}", self.made),
                    is_half_ended: false,
                };
                let mut answer = list(&agent);
                answer["credential"] = json!(
                    self.malformed
                        .take()
                        .unwrap_or_else(|| agent.credential.clone())
                );
                self.agents.push(agent);
                if self.lost_answers > 0 {
                    self.lost_answers -= 1;
                    bail!("the answer was lost");
                }
                (201, answer.to_string())
            }
            ("GET", Some("")) => {
                let agents: Vec<_> = self.agents.iter().map(list).collect();
                (200, json!({ "agent_credentials": agents }).to_string())
            }
            ("DELETE", Some(id)) => {
                let id = id.trim_start_matches('/');
                match self.agents.iter().position(|agent| agent.id == id) {
                    Some(index) => self.end(index),
                    None => refusal(
                        404,
                        "not_found",
                        "That computer isn't using the Thock Agent.",
                    ),
                }
            }
            _ => refusal(404, "not_found", "No such route."),
        }))
    }
}

fn refusal(status: u16, code: &str, sentence: &str) -> (u16, String) {
    let body = json!({ "error": sentence, "code": code });
    (status, body.to_string())
}

/// Puts the server behind the app, and Thock Plus's credential in the keychain.
pub(crate) async fn serve(cx: &mut TestAppContext) -> Arc<Mutex<StubServer>> {
    let server = Arc::new(Mutex::new(StubServer::default()));
    cx.update(|cx| cx.set_http_client(stub_http(server.clone())));
    plus::write_credential(&plus_credential(), &cx.to_async())
        .await
        .unwrap();
    server
}

// --- both computers ---

struct Setup {
    home: Home,
    cable: Cable,
    copy: Copy,
    server: Arc<Mutex<StubServer>>,
}

/// An owner with Thock Plus, and a copy that is in step with it.
async fn setup(cx: &mut TestAppContext) -> Setup {
    let home = Home::new(cx, &[("daily/2026-12-30.md", "one\n")]).await;
    let server = serve(cx).await;
    let cable = Cable::new();
    let copy = Copy::join(cx, &home, &cable).await;
    Setup {
        home,
        cable,
        copy,
        server,
    }
}

fn service(home: &Home, cx: &TestAppContext) -> Entity<ComputerService> {
    cx.read(|cx| service_for_project(&home.project, cx))
        .unwrap()
}

async fn choose(home: &Home, name: &str, may_use_agent: bool, cx: &mut TestAppContext) {
    service(home, cx)
        .update(cx, |service, cx| {
            service.set_may_use_agent(name.to_string(), may_use_agent, cx)
        })
        .await
        .unwrap();
}

fn access(home: &Home, name: &str, cx: &TestAppContext) -> Option<AgentAccess> {
    service(home, cx).read_with(cx, |service, _| {
        let computers = service.computers().into_iter();
        computers
            .filter(|computer| computer.name == name)
            .map(|computer| computer.agent)
            .next()
    })
}

fn problem(home: &Home, cx: &TestAppContext) -> Option<String> {
    service(home, cx).read_with(cx, |service, _| {
        service.agent_problem().map(|problem| problem.to_string())
    })
}

fn config(home: &Home) -> ComputersConfig {
    let text = home
        .fs
        .read_file_sync(Path::new("/vault").join(COMPUTERS_FILE))
        .unwrap();
    ComputersConfig::parse(std::str::from_utf8(&text).unwrap()).unwrap()
}

/// The names under which agent credentials are kept.
fn kept(cx: &TestAppContext) -> Vec<String> {
    let entries = cx.read(|cx| cx.global::<TestKeychain>().0.entries());
    entries
        .into_iter()
        .filter(|entry| entry.starts_with(KEYCHAIN_PREFIX))
        .collect()
}

fn waiting(cx: &TestAppContext) -> Vec<String> {
    let mut kept = kept(cx);
    kept.retain(|entry| entry.contains("/waiting/"));
    kept
}

fn has_plus(cx: &TestAppContext) -> bool {
    let entries = cx.read(|cx| cx.global::<TestKeychain>().0.entries());
    entries.iter().any(|entry| entry == PLUS_URL)
}

async fn id_of(copy: &Copy) -> String {
    let fs: Arc<dyn Fs> = copy.fs.clone();
    vault_id(&fs, &copy.root).await.unwrap().unwrap()
}

async fn wait_for_access(home: &Home, access_is: AgentAccess, cx: &TestAppContext) {
    wait_until(cx, "the computer has what it was allowed", || {
        access(home, LAPTOP, cx) == Some(access_is)
    })
    .await;
}

/// Nothing that opens anything is in a file of either computer.
fn assert_no_credential_in_a_file(setup: &Setup) {
    for fs in [&setup.home.fs, &setup.copy.fs] {
        for path in fs.files() {
            let bytes = fs.read_file_sync(&path).unwrap();
            let text = String::from_utf8_lossy(&bytes);
            for prefix in ["tpa_", "tpk_"] {
                assert!(!text.contains(prefix), "{prefix} in {}", path.display());
            }
        }
    }
}

/// Lets time go by, with what the other computer needs real time for.
async fn pass(cx: &TestAppContext, time: Duration) {
    for _ in 0..40 {
        cx.executor().advance_clock(time / 40);
        cx.executor().timer(Duration::from_millis(1)).await;
    }
}

#[test]
fn only_an_agent_credential_passes_for_one() {
    let random = "0123456789abcdef".repeat(4);
    assert!(is_agent_credential(&format!("tpa_{random}")));
    for text in [
        String::new(),
        random.clone(),
        format!("tpk_{random}"),
        format!("tpa_{}", random.to_uppercase()),
        format!("tpa_{random}0"),
        format!("tpa_{}", &random[1..]),
        format!("tpa_{random}\n"),
        format!("tpa_{}é", &random[2..]),
    ] {
        assert!(!is_agent_credential(&text), "{text:?}");
    }
    assert!(is_id("0123456789abcdef"));
    for id in ["", "../v1/disconnect", "0123456789ABCDEF", "me"] {
        assert!(!is_id(id), "{id:?}");
    }
}

#[gpui::test]
async fn an_allowed_computer_has_the_thock_agent_with_the_owner_out_of_reach(
    cx: &mut TestAppContext,
) {
    let setup = setup(cx).await;
    choose(&setup.home, LAPTOP, true, cx).await;
    wait_for_access(&setup.home, AgentAccess::Yes, cx).await;
    // The owner no longer has it, and the copy has it under a name of its own.
    let own = own_url(&id_of(&setup.copy).await);
    assert_eq!(kept(cx), [own]);
    assert_no_credential_in_a_file(&setup);

    // From here on this is a computer of its own, as far as its keychain goes.
    plus::delete_credential(&cx.to_async()).await.unwrap();
    setup.cable.cut();
    wait_until(cx, "the owner is out of reach", || {
        !setup.copy.status(cx).is_connected
    })
    .await;
    setup.server.lock().unwrap().agents.asked.clear();
    let mut chat = Chat::over(&setup.copy.project, cx);
    wait_until(cx, "the Thock Agent is there", || chat.key().is_some()).await;
    assert_eq!(chat.key().as_deref(), Some("key-of-0000000000000001"));
    assert_eq!(chat.where_to_allow(), None);
    chat.read_again();
    chat.cx.run_until_parked();

    // An older Thock there would find no Thock Plus connection.
    assert!(!has_plus(cx));
    let server = setup.server.lock().unwrap();
    assert!(!server.agents.asked.is_empty());
    for (request, bearer) in &server.agents.asked {
        assert_eq!(request, "GET /v1/entitlement");
        assert!(bearer.starts_with("tpa_"));
    }
}

#[gpui::test]
async fn a_computer_that_is_not_allowed_says_where_to_allow_it(cx: &mut TestAppContext) {
    let setup = setup(cx).await;
    // The Thock Plus credential is there, and must not be used on a copy.
    assert!(has_plus(cx));
    let mut chat = Chat::over(&setup.copy.project, cx);
    wait_until(cx, "the panel knows", || chat.is_disconnected()).await;
    let line = chat.where_to_allow().unwrap();
    assert!(line.contains("allow it on home-server"), "{line}");
    assert!(setup.server.lock().unwrap().agents.asked.is_empty());

    // An invite would bring the owner's kind of credential here.
    chat.cx
        .dispatch_action(crate::chat_panel::ConnectThockAgent);
    chat.cx.run_until_parked();
    assert!(!chat.asks_for_an_invite());
    chat.close();
    let mut chat = Chat::over(&setup.copy.project, cx);
    wait_until(cx, "the panel knows", || chat.is_disconnected()).await;
    chat.cx.dispatch_action(crate::chat_panel::ToggleChatFocus);
    chat.cx.run_until_parked();
    assert!(chat.offers_to_connect());

    // The panel follows as soon as it is allowed.
    choose(&setup.home, LAPTOP, true, cx).await;
    wait_until(cx, "the Thock Agent is there", || chat.key().is_some()).await;
    assert_eq!(chat.where_to_allow(), None);
}

/// Without a network, a computer that was allowed isn't told to be allowed.
#[gpui::test]
async fn an_allowed_computer_that_reaches_nobody_tries_again_on_use(cx: &mut TestAppContext) {
    let setup = setup(cx).await;
    choose(&setup.home, LAPTOP, true, cx).await;
    wait_for_access(&setup.home, AgentAccess::Yes, cx).await;
    setup.server.lock().unwrap().agents.is_out_of_reach = true;
    let mut chat = Chat::over(&setup.copy.project, cx);
    wait_until(cx, "the panel gave up", || chat.is_disconnected()).await;
    assert_eq!(chat.where_to_allow(), None);
    assert_eq!(kept(cx).len(), 1);
    setup.server.lock().unwrap().agents.is_out_of_reach = false;
    chat.cx
        .dispatch_action(crate::chat_panel::ConnectThockAgent);
    wait_until(cx, "the Thock Agent is there", || chat.key().is_some()).await;
}

/// A computer with Thock Plus joins another's vault with its panel open.
#[gpui::test]
async fn a_vault_that_becomes_a_copy_leaves_thock_plus(cx: &mut TestAppContext) {
    let setup = setup(cx).await;
    let state = setup.copy.text(STATE_FILE).unwrap();
    let project = setup.home.project.clone();
    cx.update(|cx| vault_role::attach(&project, cx));
    cx.update(|cx| vault_role::reload(&project, cx)).await;
    let chat = Chat::over(&project, cx);
    wait_until(cx, "the Thock Agent is there", || chat.key().is_some()).await;
    crate::owner_sync::tests::write(&setup.home.fs, STATE_FILE, &state).await;
    setup.server.lock().unwrap().agents.asked.clear();
    cx.update(|cx| vault_role::reload(&project, cx)).await;
    wait_until(cx, "the panel follows", || chat.is_disconnected()).await;
    assert!(chat.where_to_allow().is_some());
    assert!(setup.server.lock().unwrap().agents.asked.is_empty());
}

/// Nothing but the owner's own panel uses the Thock Plus credential.
#[gpui::test]
async fn the_owners_panel_stays_on_thock_plus(cx: &mut TestAppContext) {
    let setup = setup(cx).await;
    let chat = Chat::over(&setup.home.project, cx);
    wait_until(cx, "the Thock Agent is there", || chat.key().is_some()).await;
    assert_eq!(chat.key().as_deref(), Some("key-of-the-owner"));
    choose(&setup.home, LAPTOP, true, cx).await;
    wait_for_access(&setup.home, AgentAccess::Yes, cx).await;
    chat.cx.run_until_parked();
    assert_eq!(chat.key().as_deref(), Some("key-of-the-owner"));
}

#[gpui::test]
async fn turning_it_off_ends_it_and_the_panel_falls_back(cx: &mut TestAppContext) {
    let setup = setup(cx).await;
    choose(&setup.home, LAPTOP, true, cx).await;
    let chat = Chat::over(&setup.copy.project, cx);
    wait_until(cx, "the Thock Agent is there", || chat.key().is_some()).await;

    choose(&setup.home, LAPTOP, false, cx).await;
    assert!(setup.server.lock().unwrap().agents.names().is_empty());
    wait_until(cx, "the panel falls back", || chat.is_disconnected()).await;
    assert!(chat.where_to_allow().is_some());
    wait_until(cx, "nothing of it is kept", || kept(cx).is_empty()).await;
    assert_eq!(access(&setup.home, LAPTOP, cx), Some(AgentAccess::No));
    assert_eq!(config(&setup.home).ending_agent_credentials, [""; 0]);
    assert_eq!(config(&setup.home).computers[0].agent_credential_id, None);
}

/// The account stopped for a while, or the credential was lost on the other
/// side. Nobody can see that, so choosing it again has to help.
#[gpui::test]
async fn allowing_it_again_replaces_what_the_computer_has(cx: &mut TestAppContext) {
    let setup = setup(cx).await;
    choose(&setup.home, LAPTOP, true, cx).await;
    wait_for_access(&setup.home, AgentAccess::Yes, cx).await;
    setup.server.lock().unwrap().agents.agents.clear();

    choose(&setup.home, LAPTOP, true, cx).await;
    wait_for_access(&setup.home, AgentAccess::Yes, cx).await;
    let entry = config(&setup.home).computers[0].clone();
    assert_eq!(
        entry.agent_credential_id.as_deref(),
        Some("0000000000000002")
    );
    assert_eq!(config(&setup.home).ending_agent_credentials, [""; 0]);
    assert_eq!(problem(&setup.home, cx), None);
    assert_eq!(setup.server.lock().unwrap().agents.names(), [LAPTOP]);
    let chat = Chat::over(&setup.copy.project, cx);
    wait_until(cx, "it works again", || {
        chat.key().as_deref() == Some("key-of-0000000000000002")
    })
    .await;

    // One that works is replaced, and not left behind.
    choose(&setup.home, LAPTOP, true, cx).await;
    wait_for_access(&setup.home, AgentAccess::Yes, cx).await;
    assert_eq!(setup.server.lock().unwrap().agents.names(), [LAPTOP]);
}

/// The server ended them all, so nothing is left to be turned off.
#[gpui::test]
async fn disconnecting_thock_plus_leaves_nothing_to_end(cx: &mut TestAppContext) {
    let setup = setup(cx).await;
    choose(&setup.home, LAPTOP, true, cx).await;
    wait_for_access(&setup.home, AgentAccess::Yes, cx).await;
    let mut chat = Chat::over(&setup.home.project, cx);
    wait_until(cx, "Thock Plus is there", || chat.key().is_some()).await;

    // Told to nobody, it is no reason to forget what is still to be ended.
    setup.server.lock().unwrap().agents.is_out_of_reach = true;
    chat.disconnect();
    wait_until(cx, "it is disconnected here", || !has_plus(cx)).await;
    assert!(
        config(&setup.home).computers[0]
            .agent_credential_id
            .is_some()
    );

    setup.server.lock().unwrap().agents.is_out_of_reach = false;
    plus::write_credential(&plus_credential(), &cx.to_async())
        .await
        .unwrap();
    chat.connect_again();
    wait_until(cx, "Thock Plus is there again", || chat.key().is_some()).await;
    chat.disconnect();
    wait_until(cx, "it is disconnected", || {
        !has_plus(cx)
            && config(&setup.home).computers[0]
                .agent_credential_id
                .is_none()
    })
    .await;
    // The computer may still use it, which is nothing to warn about for as long
    // as there is no Thock Plus.
    pass(cx, Duration::from_secs(20)).await;
    assert_eq!(problem(&setup.home, cx), None);
    let asked = setup.server.lock().unwrap().agents.asked.len();
    pass(cx, Duration::from_secs(600)).await;
    assert_eq!(setup.server.lock().unwrap().agents.asked.len(), asked);

    // Connected again, it gets one without being chosen again.
    plus::write_credential(&plus_credential(), &cx.to_async())
        .await
        .unwrap();
    chat.connect_again();
    wait_until(cx, "it has one again", || {
        setup.server.lock().unwrap().agents.names() == [LAPTOP]
    })
    .await;
    chat.disconnect();
    wait_until(cx, "it is disconnected once more", || !has_plus(cx)).await;
    choose(&setup.home, LAPTOP, false, cx).await;
    pass(cx, Duration::from_secs(20)).await;
    assert_eq!(config(&setup.home).ending_agent_credentials, [""; 0]);
    assert_eq!(problem(&setup.home, cx), None);
}

/// It was turned off while the computer was away, which finds out by itself.
#[gpui::test]
async fn a_credential_the_server_refuses_is_deleted(cx: &mut TestAppContext) {
    let setup = setup(cx).await;
    choose(&setup.home, LAPTOP, true, cx).await;
    wait_for_access(&setup.home, AgentAccess::Yes, cx).await;
    setup.cable.cut();
    wait_until(cx, "the owner is out of reach", || {
        !setup.copy.status(cx).is_connected
    })
    .await;
    let mut chat = Chat::over(&setup.copy.project, cx);
    wait_until(cx, "the Thock Agent is there", || chat.key().is_some()).await;
    choose(&setup.home, LAPTOP, false, cx).await;
    chat.cx.run_until_parked();
    assert!(chat.key().is_some());
    chat.read_again();
    wait_until(cx, "the panel falls back", || {
        chat.is_disconnected() && kept(cx).is_empty()
    })
    .await;
    assert!(chat.where_to_allow().is_some());
    // The owner's connection is not the copy's to touch.
    assert!(has_plus(cx));
}

#[gpui::test]
async fn an_end_that_fails_is_tried_until_it_works(cx: &mut TestAppContext) {
    let setup = setup(cx).await;
    choose(&setup.home, LAPTOP, true, cx).await;
    wait_for_access(&setup.home, AgentAccess::Yes, cx).await;
    setup.server.lock().unwrap().agents.half_ends = 2;
    choose(&setup.home, LAPTOP, false, cx).await;
    let id = "0000000000000001";
    assert_eq!(config(&setup.home).ending_agent_credentials, [id]);
    let said = problem(&setup.home, cx).unwrap();
    assert!(said.contains("still being turned off"), "{said}");
    pass(cx, Duration::from_secs(6)).await;
    assert!(problem(&setup.home, cx).is_some());
    pass(cx, Duration::from_secs(12)).await;
    wait_until(cx, "it is ended after all", || {
        problem(&setup.home, cx).is_none()
    })
    .await;
    assert!(setup.server.lock().unwrap().agents.names().is_empty());
    assert_eq!(config(&setup.home).ending_agent_credentials, [""; 0]);

    // The same without a network, and across a restart.
    choose(&setup.home, LAPTOP, true, cx).await;
    wait_for_access(&setup.home, AgentAccess::Yes, cx).await;
    setup.server.lock().unwrap().agents.is_out_of_reach = true;
    choose(&setup.home, LAPTOP, false, cx).await;
    assert!(problem(&setup.home, cx).is_some());
    let Setup {
        home,
        cable: _cable,
        copy: _copy,
        server,
    } = setup;
    let fs = home.fs.clone();
    home.quit(cx);
    assert_eq!(server.lock().unwrap().agents.names(), [LAPTOP]);
    server.lock().unwrap().agents.is_out_of_reach = false;
    let project = Project::test(fs.clone(), [Path::new("/vault")], cx).await;
    let home = Home::over(cx, fs, project).await;
    wait_until(cx, "it is ended after the restart", || {
        server.lock().unwrap().agents.names().is_empty()
    })
    .await;
    wait_until(cx, "nothing is left to end", || {
        config(&home).ending_agent_credentials.is_empty()
    })
    .await;
}

#[gpui::test]
async fn one_whose_answer_was_lost_is_found_and_ended(cx: &mut TestAppContext) {
    let setup = setup(cx).await;
    {
        // Another vault of the person's has a computer of the same name.
        let agents = &mut setup.server.lock().unwrap().agents;
        agents.made = 1;
        agents.agents.push(StubAgent {
            id: format!("{:016x}", 1),
            name: LAPTOP.to_string(),
            credential: format!("tpa_{:064x}", 1),
            is_half_ended: false,
        });
        agents.lost_answers = 1;
    }
    choose(&setup.home, LAPTOP, true, cx).await;
    assert_eq!(access(&setup.home, LAPTOP, cx), Some(AgentAccess::Waiting));
    let said = problem(&setup.home, cx).unwrap();
    assert!(
        said.contains("isn't ready for work-laptop yet: Thock Plus can't be reached"),
        "{said}"
    );
    assert_eq!(setup.server.lock().unwrap().agents.agents.len(), 2);
    pass(cx, Duration::from_secs(6)).await;
    wait_for_access(&setup.home, AgentAccess::Yes, cx).await;
    let server = setup.server.lock().unwrap();
    let ids: Vec<&str> = server
        .agents
        .agents
        .iter()
        .map(|agent| agent.id.as_str())
        .collect();
    assert_eq!(ids, ["0000000000000001", "0000000000000003"]);
}

#[gpui::test]
async fn disconnecting_a_computer_ends_it(cx: &mut TestAppContext) {
    let setup = setup(cx).await;
    choose(&setup.home, LAPTOP, true, cx).await;
    let chat = Chat::over(&setup.copy.project, cx);
    wait_until(cx, "the Thock Agent is there", || chat.key().is_some()).await;
    service(&setup.home, cx)
        .update(cx, |service, cx| {
            service.forget_computer(LAPTOP.to_string(), cx)
        })
        .await
        .unwrap();
    wait_until(cx, "it is ended", || {
        setup.server.lock().unwrap().agents.names().is_empty()
    })
    .await;
    wait_until(cx, "the panel falls back", || {
        chat.is_disconnected() && kept(cx).is_empty()
    })
    .await;
    assert_eq!(access(&setup.home, LAPTOP, cx), None);
}

#[gpui::test]
async fn it_reaches_only_its_computer_and_survives_a_restart(cx: &mut TestAppContext) {
    let setup = setup(cx).await;
    let Setup {
        home,
        cable,
        copy,
        server,
    } = setup;
    // Allowed before the computer is there to be given it, and with another
    // one connected.
    cable.cut();
    wait_until(cx, "the laptop is gone", || !copy.status(cx).is_connected).await;
    let other_cable = Cable::new();
    let other = Copy::join_as(cx, &home, &other_cable, "/other", "old-laptop").await;
    choose(&home, LAPTOP, true, cx).await;
    pass(cx, Duration::from_secs(5)).await;
    assert_eq!(kept(cx), [waiting_url("0000000000000001")]);
    assert_eq!(access(&home, LAPTOP, cx), Some(AgentAccess::Waiting));
    assert_eq!(access(&home, "old-laptop", cx), Some(AgentAccess::No));
    // `--copy-secrets` takes it along to a service.
    let text = home
        .fs
        .read_file_sync(Path::new("/vault").join(COMPUTERS_FILE))
        .unwrap();
    let secrets = crate::computer_service::kept_secrets(std::str::from_utf8(&text).unwrap());
    let secrets = secrets.unwrap();
    assert!(
        secrets
            .iter()
            .any(|secret| secret.url == waiting_url("0000000000000001"))
    );
    assert!(!format!("{secrets:?}").contains("tpa_"));

    other_cable.cut();
    other.quit(cx).await;
    let fs = home.fs.clone();
    home.quit(cx);
    assert_eq!(kept(cx), [waiting_url("0000000000000001")]);
    let project = Project::test(fs.clone(), [Path::new("/vault")], cx).await;
    let home = Home::over(cx, fs, project).await;
    cable.lead_to(&home, cx);
    pass(cx, Duration::from_secs(60)).await;
    wait_for_access(&home, AgentAccess::Yes, cx).await;
    assert_eq!(kept(cx), [own_url(&id_of(&copy).await)]);
    let own = read_own(&id_of(&copy).await, &cx.to_async()).await.unwrap();
    assert_eq!(own.unwrap().as_str(), format!("tpa_{:064x}", 1));
    // It was made once.
    assert_eq!(server.lock().unwrap().agents.made, 1);
}

/// The one that waited is gone from the keychain, as on a restored computer.
#[gpui::test]
async fn one_that_can_not_be_handed_over_is_made_again(cx: &mut TestAppContext) {
    let setup = setup(cx).await;
    setup.cable.cut();
    wait_until(cx, "the laptop is gone", || {
        !setup.copy.status(cx).is_connected
    })
    .await;
    choose(&setup.home, LAPTOP, true, cx).await;
    delete_waiting("0000000000000001", &cx.to_async())
        .await
        .unwrap();
    setup.cable.lead_to(&setup.home, cx);
    pass(cx, Duration::from_secs(60)).await;
    wait_for_access(&setup.home, AgentAccess::Yes, cx).await;
    let server = setup.server.lock().unwrap();
    assert_eq!(server.agents.names(), [LAPTOP]);
    assert_eq!(server.agents.agents[0].id, "0000000000000002");
}

#[gpui::test]
async fn a_malformed_credential_is_refused_and_not_kept(cx: &mut TestAppContext) {
    let setup = setup(cx).await;
    // From the server: the kind that opens everything, and nonsense.
    for malformed in [plus_credential(), "tpa_short".to_string()] {
        setup.server.lock().unwrap().agents.malformed = Some(malformed.clone());
        choose(&setup.home, LAPTOP, true, cx).await;
        assert_eq!(kept(cx), [""; 0]);
        let said = problem(&setup.home, cx).unwrap();
        assert!(!said.contains(&malformed), "{said}");
        choose(&setup.home, LAPTOP, false, cx).await;
    }

    // From an owner, over the connection.
    let id = id_of(&setup.copy).await;
    for malformed in [plus_credential(), "tpa_../..".to_string(), String::new()] {
        setup.copy.editor.update(cx, |editor, cx| {
            editor.keep_agent_credential(
                "0000000000000009".to_string(),
                Secret::from_text(malformed),
                cx,
            )
        });
        cx.run_until_parked();
        assert!(read_own(&id, &cx.to_async()).await.unwrap().is_none());
        assert_eq!(kept(cx), [""; 0]);
    }
    assert!(setup.copy.status(cx).is_connected);
}

async fn remove(copy: &Copy, cx: &mut TestAppContext) -> crate::editor_sync::Removed {
    cx.update(|cx| EditorSync::remove(&copy.editor, Vec::new(), cx))
        .await
        .unwrap()
}

#[gpui::test]
async fn removing_the_copy_ends_it_with_the_owner_out_of_reach(cx: &mut TestAppContext) {
    let setup = setup(cx).await;
    choose(&setup.home, LAPTOP, true, cx).await;
    wait_for_access(&setup.home, AgentAccess::Yes, cx).await;
    setup.cable.cut();
    wait_until(cx, "the owner is out of reach", || {
        !setup.copy.status(cx).is_connected
    })
    .await;
    let removed = remove(&setup.copy, cx).await;
    assert!(!removed.is_forgotten && removed.is_agent_ended);
    let server = setup.server.lock().unwrap();
    assert!(server.agents.names().is_empty());
    let (request, bearer) = server.agents.asked.last().unwrap();
    assert_eq!(request, "DELETE /v1/agent-credentials/me");
    assert!(bearer.starts_with("tpa_"));
    assert_eq!(kept(cx), [""; 0]);
    assert!(setup.copy.fs.files().is_empty());
}

/// A copy that stays after all goes on with what it has.
#[gpui::test]
async fn a_copy_that_is_not_removed_keeps_it(cx: &mut TestAppContext) {
    let setup = setup(cx).await;
    choose(&setup.home, LAPTOP, true, cx).await;
    wait_for_access(&setup.home, AgentAccess::Yes, cx).await;
    setup.cable.cut();
    wait_until(cx, "the owner is out of reach", || {
        !setup.copy.status(cx).is_connected
    })
    .await;
    let before = kept(cx);
    assert_eq!(before.len(), 1);
    let is_reached = std::rc::Rc::new(std::cell::Cell::new(false));
    cx.update(|cx| {
        cx.set_global(crate::handover::HaltAt {
            point: crate::handover::Point::Forgotten,
            is_reached: is_reached.clone(),
            goes_on: false,
        })
    });
    let removed = cx.update(|cx| EditorSync::remove(&setup.copy.editor, Vec::new(), cx));
    wait_until(cx, "the last look is next", || is_reached.get()).await;
    setup.copy.write("daily/2026-12-30.md", "two\n").await;
    cx.update(|cx| cx.global_mut::<crate::handover::HaltAt>().goes_on = true);
    removed.await.unwrap_err();
    assert_eq!(kept(cx), before);
    assert_eq!(setup.server.lock().unwrap().agents.names(), [LAPTOP]);
}

#[gpui::test]
async fn a_copy_is_removed_even_when_it_can_not_be_ended(cx: &mut TestAppContext) {
    let setup = setup(cx).await;
    choose(&setup.home, LAPTOP, true, cx).await;
    wait_for_access(&setup.home, AgentAccess::Yes, cx).await;
    setup.cable.cut();
    wait_until(cx, "the owner is out of reach", || {
        !setup.copy.status(cx).is_connected
    })
    .await;
    setup.server.lock().unwrap().agents.is_out_of_reach = true;
    let removed = remove(&setup.copy, cx).await;
    assert!(!removed.is_forgotten && !removed.is_agent_ended);
    let said = copy_modals::removed_sentence(&removed);
    assert!(said.contains("couldn't be ended from here"), "{said}");
    assert!(
        said.contains("disconnect this computer on home-server"),
        "{said}"
    );
    assert!(setup.copy.fs.files().is_empty());
    assert_eq!(kept(cx), [""; 0]);
}

/// §11.3: what the copy was allowed goes on, and so does the panel.
#[gpui::test]
async fn a_copy_kept_as_a_vault_of_its_own_keeps_it(cx: &mut TestAppContext) {
    let setup = setup(cx).await;
    choose(&setup.home, LAPTOP, true, cx).await;
    wait_for_access(&setup.home, AgentAccess::Yes, cx).await;
    let before = kept(cx);
    plus::delete_credential(&cx.to_async()).await.unwrap();
    cx.update(|cx| EditorSync::keep_as_own(&setup.copy.editor, cx))
        .await
        .unwrap();
    assert_eq!(
        cx.read(|cx| vault_role::vault_role(&setup.copy.project, cx)),
        Some(VaultRole::Solo)
    );
    assert_eq!(kept(cx), before);
    assert_eq!(setup.server.lock().unwrap().agents.names(), [LAPTOP]);
    let chat = Chat::over(&setup.copy.project, cx);
    wait_until(cx, "the Thock Agent is there", || chat.key().is_some()).await;
    assert_eq!(chat.key().as_deref(), Some("key-of-0000000000000001"));
}

/// The checkbox of the modal: the choice goes with the link.
#[gpui::test]
async fn a_link_can_carry_the_permission(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[("a.md", "one\n")]).await;
    let server = serve(cx).await;
    for (name, may_use_agent) in [("work-laptop", true), ("old-laptop", false)] {
        let invite = new_invite(&home, cx).await;
        service(&home, cx).update(cx, |service, _| {
            service.set_link_may_use_agent(may_use_agent)
        });
        crate::computer_link::pair_with_owner(&invite, name, &cx.executor())
            .await
            .unwrap();
    }
    wait_until(cx, "one is made", || waiting(cx).len() == 1).await;
    cx.run_until_parked();
    assert_eq!(server.lock().unwrap().agents.names(), ["work-laptop"]);
    let listed = config(&home).computers;
    let allowed: Vec<bool> = listed
        .iter()
        .map(|computer| computer.may_use_agent)
        .collect();
    assert_eq!(allowed, [true, false]);
}

/// For the handover (§11.1).
#[gpui::test]
async fn an_owner_can_make_one_for_itself(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[("a.md", "one\n")]).await;
    let server = serve(cx).await;
    server.lock().unwrap().agents.lost_answers = 1;
    let mut async_cx = cx.to_async();
    make_for_this_computer("the-vault", "home-server", &mut async_cx)
        .await
        .unwrap_err();
    assert!(server.lock().unwrap().agents.names().is_empty());
    assert_eq!(kept(cx), [""; 0]);

    let id = make_for_this_computer("the-vault", "home-server", &mut async_cx)
        .await
        .unwrap();
    assert_eq!(id, "0000000000000002");
    assert_eq!(kept(cx), [own_url("the-vault")]);
    let own = read_own("the-vault", &async_cx).await.unwrap().unwrap();
    let server_side = PlusServer::new(&async_cx).await;
    server_side.end_itself(&own).await.unwrap();
    assert!(server.lock().unwrap().agents.names().is_empty());
    // One that is dead already is ended as well.
    server_side.end_itself(&own).await.unwrap();
    drop(home);
}
