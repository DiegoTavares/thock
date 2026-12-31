package main

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"
)

// Agent credentials and the credential rotation
// (thock/specs/v65-vault-owner.md §7.7, §7.8, §13 steps 7 and 8).

// The only routes an agent credential opens. A route added to routeTable is
// refused to it by TestAnAgentCredentialOpensNoOtherRoute unless listed here.
var agentRoutes = []string{"GET /v1/entitlement", "DELETE /v1/agent-credentials/me"}

func (h *harness) mustAllowAgent(owner, name string) (id, credential string) {
	h.t.Helper()
	status, body := h.call("POST", "/v1/agent-credentials", owner, map[string]any{"name": name})
	if status != http.StatusCreated {
		h.t.Fatalf("agent credential: %d %v", status, body)
	}
	return body["id"].(string), body["credential"].(string)
}

func (h *harness) mustEntitlement(credential string) map[string]any {
	h.t.Helper()
	status, body := h.entitlement(credential)
	if status != http.StatusOK {
		h.t.Fatalf("entitlement: %d %v", status, body)
	}
	return body
}

func (h *harness) agents(owner string) []map[string]any {
	h.t.Helper()
	status, body := h.call("GET", "/v1/agent-credentials", owner, nil)
	if status != http.StatusOK {
		h.t.Fatalf("agent credentials: %d %v", status, body)
	}
	listed := []map[string]any{}
	for _, item := range body["agent_credentials"].([]any) {
		listed = append(listed, item.(map[string]any))
	}
	return listed
}

func (h *harness) agentRow(owner, id string) agentCredential {
	h.t.Helper()
	agent, err := h.server.store.agentByID(context.Background(), h.user(owner).ID, id)
	if err != nil {
		h.t.Fatalf("agent row %s: %v", id, err)
	}
	return agent
}

func (h *harness) mustSpend(hash string, usd float64) {
	h.t.Helper()
	if err := h.gateway.spend(hash, usd); err != nil {
		h.t.Fatal(err)
	}
}

func (h *harness) rotate(credential, next string) (int, map[string]any) {
	h.t.Helper()
	return h.call("POST", "/v1/credential/rotate", credential, map[string]any{"new_credential_hash": hashCredential(next)})
}

func (h *harness) mustRotate(credential, next string) {
	h.t.Helper()
	if status, body := h.rotate(credential, next); status != http.StatusNoContent {
		h.t.Fatalf("rotate: %d %v", status, body)
	}
}

func (h *harness) mustBeUnauthorized(what, method, path, token string) {
	h.t.Helper()
	status, body := h.call(method, path, token, map[string]any{})
	if status != http.StatusUnauthorized || body["code"] != "unauthorized" {
		h.t.Errorf("%s: %d %v", what, status, body)
	}
}

func routeRequest(pattern string) (method, path string) {
	if pattern == "/" {
		return "GET", "/"
	}
	return concretePath(pattern)
}

func allRoutes() []string {
	return protectedRoutes(authPublic, authUser, authVault, authAdmin, authBlobToken, authAgent)
}

func newPlusCredential(digit string) string { return "tpk_" + strings.Repeat(digit, 64) }

// --- step 7 ---

func TestAnAgentCredentialReadsTheEntitlementWithItsOwnKey(t *testing.T) {
	h := newSyncHarness(t)
	h.mustGrant(h.phone)
	id, agent := h.mustAllowAgent(h.desk, "  Work laptop ")
	if !hex16.MatchString(id) || !strings.HasPrefix(agent, "tpa_") || len(agent) != len("tpa_")+64 {
		t.Fatalf("credential shape: %q %q", id, agent)
	}
	if !h.gateway.mintedAndRevoked(2, 0) {
		t.Fatal("the key is minted on first use, not when the credential is made")
	}
	if listed := h.agents(h.desk); len(listed) != 1 || listed[0]["last_used_at"] != nil {
		t.Fatalf("an unused credential: %v", listed)
	}

	h.clock = h.clock.Add(time.Hour)
	entitlement := h.mustEntitlement(agent)
	u := h.user(h.desk)
	key := h.agentRow(h.desk, id).Gateway
	if key.Hash == "" || key.Hash == u.Gateway.Hash || key.Hash == u.PhoneGateway.Hash {
		t.Fatalf("the credential needs a key of its own: %+v", key)
	}
	if got := grantedKey(entitlement); got != key.Secret || got == u.Gateway.Secret || got == u.PhoneGateway.Secret {
		t.Fatalf("the entitlement carries the wrong key: %q", got)
	}
	if minted, _ := h.gateway.lookup(key.Hash); minted.LimitUSD != 5 || minted.Disabled {
		t.Fatalf("the key is capped like the desk's: %+v", minted)
	}
	if grantedKey(h.mustEntitlement(agent)) != key.Secret || !h.gateway.mintedAndRevoked(3, 0) {
		t.Fatal("a second read should return the same key")
	}

	// The same answer as the owner's, but for the key and the vault.
	desk := h.mustEntitlement(h.desk)
	if desk["vault"] == nil || grantedKey(desk) != u.Gateway.Secret {
		t.Fatalf("the desk's own answer: %v", desk)
	}
	if _, present := entitlement["vault"]; present {
		t.Fatalf("an agent credential must not see the vault: %v", entitlement)
	}
	delete(desk, "vault")
	desk["gateway"].(map[string]any)["api_key"] = key.Secret
	if fmt.Sprint(desk) != fmt.Sprint(entitlement) {
		t.Fatalf("the answers differ:\ndesk  %v\nagent %v", desk, entitlement)
	}

	listed := h.agents(h.desk)
	if len(listed) != 1 || len(listed[0]) != 4 || listed[0]["id"] != id || listed[0]["name"] != "Work laptop" ||
		listed[0]["created_at"] != "2026-09-11T12:00:00Z" || listed[0]["last_used_at"] != "2026-09-11T13:00:00Z" {
		t.Fatalf("the list carries id, name and the two times: %v", listed)
	}
}

func TestAnAgentCredentialOpensNoOtherRoute(t *testing.T) {
	h := newSyncHarness(t)
	h.mustUpload("notes/a.md", 0, "alpha")
	id, agent := h.mustAllowAgent(h.desk, "Work laptop")
	grantedKey(h.mustEntitlement(agent))
	unknown := "tpa_" + strings.Repeat("0", 64)
	body := []byte("{}")

	for _, pattern := range allRoutes() {
		if slices.Contains(agentRoutes, pattern) {
			continue
		}
		t.Run(pattern, func(t *testing.T) {
			method, path := routeRequest(pattern)
			got, gotBody := h.raw(method, h.http.URL+path, agent, body, "application/json")
			if routeTable[pattern] == authPublic {
				// Open to anyone, so the credential must make no difference.
				want, wantBody := h.raw(method, h.http.URL+path, "", body, "application/json")
				if got.StatusCode != want.StatusCode || !bytes.Equal(gotBody, wantBody) {
					t.Fatalf("with the credential %d %s, without %d %s", got.StatusCode, gotBody, want.StatusCode, wantBody)
				}
				return
			}
			want, wantBody := h.raw(method, h.http.URL+path, unknown, body, "application/json")
			if got.StatusCode != http.StatusUnauthorized || want.StatusCode != http.StatusUnauthorized || !bytes.Equal(gotBody, wantBody) {
				t.Fatalf("agent %d %s, unknown %d %s", got.StatusCode, gotBody, want.StatusCode, wantBody)
			}
		})
	}
	h.mustBeUnauthorized("ending itself through the owner's route", "DELETE", "/v1/agent-credentials/"+id, agent)

	// None of it did anything.
	if status, vault := h.call("GET", "/v1/vault", h.phone, nil); status != http.StatusOK || vault["file_count"].(float64) != 1 {
		t.Fatalf("the vault and the phone should be untouched: %d %v", status, vault)
	}
	h.mustEntitlement(h.desk)
	h.mustEntitlement(agent)
}

func TestTheAgentsOwnRouteRefusesEveryOtherCredential(t *testing.T) {
	h := newSyncHarness(t)
	_, agent := h.mustAllowAgent(h.desk, "Work laptop")
	for name, token := range map[string]string{
		"none": "", "owner": h.desk, "phone": h.phone, "admin": "admin-secret",
		"unknown agent": "tpa_" + strings.Repeat("0", 64), "agent hash": hashCredential(agent),
		"prefixed hash": "tpa_" + hashCredential(agent), "other case": strings.ToUpper(agent),
	} {
		h.mustBeUnauthorized("ending itself as "+name, "DELETE", "/v1/agent-credentials/me", token)
		if name != "owner" {
			h.mustBeUnauthorized("entitlement as "+name, "GET", "/v1/entitlement", token)
		}
	}
	h.mustEntitlement(agent)
}

func TestSpendOnAgentKeysDrawsOnTheOneAllowance(t *testing.T) {
	h := newSyncHarness(t)
	h.mustGrant(h.phone)
	firstID, first := h.mustAllowAgent(h.desk, "Work laptop")
	secondID, second := h.mustAllowAgent(h.desk, "Travel laptop")
	h.mustEntitlement(first)
	h.mustEntitlement(second)
	u := h.user(h.desk)
	hashes := map[string]string{
		"desk": u.Gateway.Hash, "phone": u.PhoneGateway.Hash,
		"first agent": h.agentRow(h.desk, firstID).Gateway.Hash, "second agent": h.agentRow(h.desk, secondID).Gateway.Hash,
	}
	expectKeys := func(step string, disabled bool, limits map[string]float64) {
		t.Helper()
		for name, hash := range hashes {
			if key, _ := h.gateway.lookup(hash); key.Disabled != disabled || key.LimitUSD != limits[name] {
				t.Fatalf("%s: the %s key: %+v, want disabled %v and limit %v", step, name, key, disabled, limits[name])
			}
		}
	}

	for _, hash := range hashes {
		h.mustSpend(hash, 0.5)
	}
	h.clock = h.clock.Add(time.Minute)
	for name, credential := range map[string]string{"desk": h.desk, "first agent": first, "second agent": second} {
		if got := h.mustEntitlement(credential); got["used_units"].(float64) != 200 || got["remaining_units"].(float64) != 300 || got["status"] != "active" {
			t.Fatalf("the %s should see the shared balance: %v", name, got)
		}
	}

	// One agent spends the rest; its own poll is what notices.
	h.mustSpend(hashes["first agent"], 3)
	h.clock = h.clock.Add(time.Minute)
	if got := h.mustEntitlement(first); got["status"] != "exhausted" || got["used_units"].(float64) != 500 {
		t.Fatalf("after the pool ran dry: %v", got)
	}
	expectKeys("exhausted", true, map[string]float64{"desk": 5, "phone": 5, "first agent": 5, "second agent": 5})

	// A credential first used now gets a key that is off.
	lateID, late := h.mustAllowAgent(h.desk, "Late laptop")
	if got := h.mustEntitlement(late); got["status"] != "exhausted" {
		t.Fatalf("a first use into a spent allowance: %v", got)
	}
	if key, _ := h.gateway.lookup(h.agentRow(h.desk, lateID).Gateway.Hash); !key.Disabled {
		t.Fatalf("its key must not work until there is a balance: %+v", key)
	}

	h.clock = h.clock.Add(31 * 24 * time.Hour)
	if got := h.mustEntitlement(h.desk); got["status"] != "active" || got["used_units"].(float64) != 0 {
		t.Fatalf("after the rollover: %v", got)
	}
	hashes["late agent"] = h.agentRow(h.desk, lateID).Gateway.Hash
	expectKeys("new cycle", false, map[string]float64{"desk": 5.5, "phone": 5.5, "first agent": 8.5, "second agent": 5.5, "late agent": 5})
	h.mustSpend(hashes["second agent"], 1)
	h.clock = h.clock.Add(time.Minute)
	if got := h.mustEntitlement(h.desk); got["used_units"].(float64) != 100 {
		t.Fatalf("only spend since the rollover counts: %v", got)
	}

	status, body := h.call("POST", "/admin/users/"+u.ID+"/allowance", "admin-secret", map[string]any{"reset": true})
	if status != http.StatusOK || body["used_units"].(float64) != 0 {
		t.Fatalf("an admin reset moves every baseline: %d %v", status, body)
	}
	status, body = h.call("POST", "/admin/users/"+u.ID+"/allowance", "admin-secret", map[string]any{"adjust_units": 200})
	if status != http.StatusOK || body["remaining_units"].(float64) != 700 {
		t.Fatalf("top-up: %d %v", status, body)
	}
	expectKeys("top-up", false, map[string]float64{"desk": 7.5, "phone": 7.5, "first agent": 10.5, "second agent": 8.5, "late agent": 7})
}

func TestDeletingAnAgentCredentialEndsItAndItsKey(t *testing.T) {
	for name, end := range map[string]func(h *syncHarness, id, agent string) int{
		"by the owner": func(h *syncHarness, id, _ string) int {
			status, _ := h.call("DELETE", "/v1/agent-credentials/"+id, h.desk, nil)
			return status
		},
		"by itself": func(h *syncHarness, _, agent string) int {
			status, _ := h.call("DELETE", "/v1/agent-credentials/me", agent, nil)
			return status
		},
	} {
		t.Run(name, func(t *testing.T) {
			h := newSyncHarness(t)
			id, agent := h.mustAllowAgent(h.desk, "Work laptop")
			otherID, other := h.mustAllowAgent(h.desk, "Travel laptop")
			h.mustEntitlement(agent)
			h.mustEntitlement(other)
			hash := h.agentRow(h.desk, id).Gateway.Hash
			h.mustSpend(hash, 2)

			if status := end(h, id, agent); status != http.StatusNoContent {
				t.Fatalf("delete: %d", status)
			}
			if key, _ := h.gateway.lookup(hash); !key.Revoked {
				t.Fatalf("its key should be deleted at the gateway: %+v", key)
			}
			h.mustBeUnauthorized("an ended credential's entitlement", "GET", "/v1/entitlement", agent)
			h.mustBeUnauthorized("ending it again", "DELETE", "/v1/agent-credentials/me", agent)
			if status, body := h.call("DELETE", "/v1/agent-credentials/"+id, h.desk, nil); status != http.StatusNotFound || body["code"] != "not_found" {
				t.Fatalf("deleting it again: %d %v", status, body)
			}
			if listed := h.agents(h.desk); len(listed) != 1 || listed[0]["id"] != otherID {
				t.Fatalf("only the other one is left: %v", listed)
			}
			// What it spent still counts, at once: making credentials over and
			// over must not refill the allowance.
			if got := h.mustEntitlement(other); got["used_units"].(float64) != 200 {
				t.Fatalf("the ended credential's spend left the pool: %v", got)
			}
			if got := h.mustEntitlement(h.desk); got["used_units"].(float64) != 200 {
				t.Fatalf("the desk's balance: %v", got)
			}
		})
	}
}

func TestAnUnusedAgentCredentialEndsWithoutTheGateway(t *testing.T) {
	h := newHarness(t)
	owner, _ := h.connect(h.invite())
	id, _ := h.mustAllowAgent(owner, "Work laptop")
	counting := h.countGatewayCalls()
	if status, body := h.call("DELETE", "/v1/agent-credentials/"+id, owner, nil); status != http.StatusNoContent {
		t.Fatalf("delete: %d %v", status, body)
	}
	if len(counting.calls) != 0 {
		t.Fatalf("no key, no gateway calls: %v", counting.calls)
	}
}

func TestAGatewayFailureStillEndsTheAgentCredential(t *testing.T) {
	h := newHarness(t)
	owner, _ := h.connect(h.invite())
	id, agent := h.mustAllowAgent(owner, "Work laptop")
	h.mustEntitlement(agent)
	hash := h.agentRow(owner, id).Gateway.Hash
	counting := h.countGatewayCalls()
	counting.failRevoke = true

	if status, body := h.call("DELETE", "/v1/agent-credentials/"+id, owner, nil); status != http.StatusBadGateway || body["code"] != "upstream" {
		t.Fatalf("delete with the gateway down: %d %v", status, body)
	}
	h.mustBeUnauthorized("the credential itself is dead at once", "GET", "/v1/entitlement", agent)
	if listed := h.agents(owner); len(listed) != 1 {
		t.Fatalf("it stays listed so the owner can retry: %v", listed)
	}
	// Until then its key is part of the pool like any other.
	h.mustSpend(hash, 5)
	h.clock = h.clock.Add(time.Minute)
	if got := h.mustEntitlement(owner); got["status"] != "exhausted" {
		t.Fatalf("the waiting key's spend: %v", got)
	}
	if key, _ := h.gateway.lookup(hash); !key.Disabled {
		t.Fatalf("the waiting key should go off with the rest: %+v", key)
	}

	counting.failRevoke = false
	if status, body := h.call("DELETE", "/v1/agent-credentials/"+id, owner, nil); status != http.StatusNoContent {
		t.Fatalf("retry: %d %v", status, body)
	}
	if key, _ := h.gateway.lookup(hash); !key.Revoked || len(h.agents(owner)) != 0 {
		t.Fatalf("after the retry: %+v", key)
	}
}

func TestAnAgentKeyGoneAtTheGatewayDoesNotStopTheAccount(t *testing.T) {
	h := newSyncHarness(t)
	h.mustGrant(h.phone)
	goneID, gone := h.mustAllowAgent(h.desk, "Work laptop")
	otherID, other := h.mustAllowAgent(h.desk, "Travel laptop")
	h.mustEntitlement(gone)
	h.mustEntitlement(other)
	u := h.user(h.desk)
	goneHash := h.agentRow(h.desk, goneID).Gateway.Hash
	hashes := []string{u.Gateway.Hash, u.PhoneGateway.Hash, h.agentRow(h.desk, otherID).Gateway.Hash}
	spendAndWait := func(usd float64) {
		t.Helper()
		for _, hash := range hashes {
			h.mustSpend(hash, usd)
		}
		h.clock = h.clock.Add(time.Minute)
	}
	expect := func(step, status string, used, remaining float64, disabled bool) {
		t.Helper()
		got := h.mustEntitlement(h.desk)
		if got["status"] != status || got["used_units"].(float64) != used || got["remaining_units"].(float64) != remaining {
			t.Fatalf("%s: %v", step, got)
		}
		for _, hash := range hashes {
			if key, _ := h.gateway.lookup(hash); key.Disabled != disabled {
				t.Fatalf("%s: key %s: %+v, want disabled %v", step, hash, key, disabled)
			}
		}
	}

	if err := h.gateway.revoke(context.Background(), goneHash); err != nil {
		t.Fatal(err)
	}
	spendAndWait(0.5)
	expect("the other keys still add up", "active", 150, 350, false)
	h.mustGrant(h.phone)
	h.mustEntitlement(other)

	// Each of these configures every key, the missing one included.
	spendAndWait(1.5)
	expect("exhausted", "exhausted", 600, 0, true)
	status, body := h.call("POST", "/admin/users/"+u.ID+"/allowance", "admin-secret", map[string]any{"adjust_units": 200})
	if status != http.StatusOK {
		t.Fatalf("top-up: %d %v", status, body)
	}
	expect("top-up", "active", 600, 100, false)
	h.clock = h.clock.Add(31 * 24 * time.Hour)
	expect("new cycle", "active", 0, 500, false)

	if status, body := h.call("DELETE", "/v1/agent-credentials/"+goneID, h.desk, nil); status != http.StatusNoContent {
		t.Fatalf("the credential can still be ended: %d %v", status, body)
	}
}

// Only an agent's key may be missing: the desk's and the phone's are what the
// account's own answers hand out.
func TestADeskOrPhoneKeyGoneAtTheGatewayStillFailsTheEntitlement(t *testing.T) {
	for name, hashOf := range map[string]func(user) string{
		"desk":  func(u user) string { return u.Gateway.Hash },
		"phone": func(u user) string { return u.PhoneGateway.Hash },
	} {
		t.Run(name, func(t *testing.T) {
			h := newSyncHarness(t)
			h.mustGrant(h.phone)
			if err := h.gateway.revoke(context.Background(), hashOf(h.user(h.desk))); err != nil {
				t.Fatal(err)
			}
			h.clock = h.clock.Add(time.Minute)
			if status, body := h.entitlement(h.desk); status != http.StatusBadGateway {
				t.Fatalf("entitlement: %d %v", status, body)
			}
		})
	}
}

func TestEndingTheAccountEndsEveryAgentCredential(t *testing.T) {
	for name, end := range map[string]func(h *syncHarness) (int, map[string]any){
		"disconnect": func(h *syncHarness) (int, map[string]any) {
			return h.call("POST", "/v1/disconnect", h.desk, nil)
		},
		"admin revoke": func(h *syncHarness) (int, map[string]any) {
			return h.call("POST", "/admin/users/"+h.user(h.desk).ID+"/revoke", "admin-secret", nil)
		},
	} {
		t.Run(name, func(t *testing.T) {
			h := newSyncHarness(t)
			_, first := h.mustAllowAgent(h.desk, "Work laptop")
			_, second := h.mustAllowAgent(h.desk, "Travel laptop")
			_, unused := h.mustAllowAgent(h.desk, "Never used")
			h.mustEntitlement(first)
			h.mustEntitlement(second)
			counting := h.countGatewayCalls()

			counting.failRevoke = true
			if status, _ := end(h); status < 500 {
				t.Fatalf("with the gateway down: %d", status)
			}
			counting.failRevoke = false
			if status, body := end(h); status != http.StatusNoContent {
				t.Fatalf("end: %d %v", status, body)
			}
			if !h.gateway.mintedAndRevoked(3, 3) {
				t.Fatal("the desk's key and both agent keys should be gone")
			}
			_, refusal := h.entitlement(h.desk)
			for _, agent := range []string{first, second, unused} {
				for _, pattern := range agentRoutes {
					method, path := concretePath(pattern)
					status, body := h.call(method, path, agent, nil)
					if status != http.StatusForbidden || fmt.Sprint(body) != fmt.Sprint(refusal) {
						t.Errorf("%s after the account ended: %d %v", pattern, status, body)
					}
				}
			}
			if !h.gateway.mintedAndRevoked(3, 3) {
				t.Fatal("nothing may be minted afterwards")
			}
			agents, err := h.server.store.listAgents(context.Background(), h.user(h.desk).ID)
			if err != nil {
				t.Fatal(err)
			}
			for _, agent := range agents {
				if agent.Gateway != (gatewayKey{}) {
					t.Errorf("a key secret was kept: %s", agent.Name)
				}
			}
		})
	}
}

func TestALapsedVaultDoesNotStopAgentCredentials(t *testing.T) {
	h := newSyncHarness(t)
	_, agent := h.mustAllowAgent(h.desk, "Work laptop")
	key := grantedKey(h.mustEntitlement(agent))
	if status, _ := h.call("POST", "/admin/users/"+h.user(h.desk).ID+"/vault/lapse", "admin-secret", map[string]any{"lapsed": true}); status != http.StatusNoContent {
		t.Fatalf("lapse: %d", status)
	}
	if got := h.mustEntitlement(agent); got["status"] != "active" || grantedKey(got) != key {
		t.Fatalf("after the lapse: %v", got)
	}
}

func TestOnlyTheOwnerManagesItsAgentCredentials(t *testing.T) {
	victim := newSyncHarness(t)
	attacker := victim.newTenant()
	id, agent := victim.mustAllowAgent(victim.desk, "Work laptop")
	victim.mustEntitlement(agent)

	for _, pattern := range []string{"POST /v1/agent-credentials", "GET /v1/agent-credentials"} {
		method, path := concretePath(pattern)
		victim.mustBeUnauthorized(pattern+" with the phone's credential", method, path, victim.phone)
	}
	victim.mustBeUnauthorized("the phone ending one", "DELETE", "/v1/agent-credentials/"+id, victim.phone)

	if listed := attacker.agents(attacker.desk); len(listed) != 0 {
		t.Fatalf("another account sees them: %v", listed)
	}
	for _, target := range []string{id, "someone", "%00", strings.Repeat("0", 16)} {
		status, body := attacker.call("DELETE", "/v1/agent-credentials/"+target, attacker.desk, nil)
		if status != http.StatusNotFound || body["code"] != "not_found" {
			t.Errorf("another account deleting %q: %d %v", target, status, body)
		}
	}
	victim.mustEntitlement(agent)
}

func TestAgentCredentialNamesAndNumberAreBounded(t *testing.T) {
	h := newHarness(t)
	owner, _ := h.connect(h.invite())
	for _, name := range []any{"", "  \n ", strings.Repeat("x", 101), "two\nlines", "nul\x00", "bell\a", "line\u2028sep", "flip\u202egnp", 7, nil} {
		status, body := h.call("POST", "/v1/agent-credentials", owner, map[string]any{"name": name})
		if status != http.StatusBadRequest || body["code"] != "bad_request" {
			t.Errorf("name %q: %d %v", name, status, body)
		}
	}
	good := []string{"Zoë’s MacBook\u00a0Pro", "仕事 👩‍💻", "<b>laptop</b>", strings.Repeat("é", 100)}
	for i := range maxAgentCredentials {
		h.mustAllowAgent(owner, good[i%len(good)])
	}
	for i, listed := range h.agents(owner) {
		if !slices.Contains(good, listed["name"].(string)) {
			t.Errorf("name %d came back as %q", i, listed["name"])
		}
	}
	status, body := h.call("POST", "/v1/agent-credentials", owner, map[string]any{"name": "One more"})
	if status != http.StatusConflict || body["code"] != "too_many_agents" {
		t.Fatalf("past the cap: %d %v", status, body)
	}
	h.call("DELETE", "/v1/agent-credentials/"+h.agents(owner)[0]["id"].(string), owner, nil)
	h.mustAllowAgent(owner, "One more")
}

func TestAgentCredentialsAreStoredOnlyAsHashes(t *testing.T) {
	h := newHarness(t)
	owner, _ := h.connect(h.invite())
	id, agent := h.mustAllowAgent(owner, "Work laptop")
	h.mustEntitlement(agent)
	var row, hash string
	err := h.server.store.pool.QueryRow(context.Background(), "select a::text, credential_hash from agent_credentials a where id = $1", id).Scan(&row, &hash)
	if err != nil {
		t.Fatal(err)
	}
	if hash != hashCredential(agent) || strings.Contains(row, strings.TrimPrefix(agent, "tpa_")) {
		t.Fatal("the credential must be stored only as its hash")
	}
}

func TestConcurrentFirstUsesOfAnAgentCredentialMintOneKey(t *testing.T) {
	h := newHarness(t)
	owner, _ := h.connect(h.invite())
	_, agent := h.mustAllowAgent(owner, "Work laptop")
	keys := make([]string, 6)
	var group sync.WaitGroup
	for i := range keys {
		group.Go(func() {
			request, err := http.NewRequest("GET", h.http.URL+"/v1/entitlement", nil)
			if err != nil {
				return
			}
			request.Header.Set("Authorization", "Bearer "+agent)
			response, err := http.DefaultClient.Do(request)
			if err != nil {
				return
			}
			defer response.Body.Close()
			var body entitlementResponse
			if err := json.NewDecoder(response.Body).Decode(&body); err == nil && body.Gateway != nil {
				keys[i] = body.Gateway.APIKey
			}
		})
	}
	group.Wait()
	for _, key := range keys {
		if key == "" || key != keys[0] {
			t.Fatalf("every caller should get the one key: %v", keys)
		}
	}
	if !h.gateway.mintedAndRevoked(2, 0) {
		t.Fatal("racing first uses must not mint more than one key")
	}
}

// Merging deploys the server before any app knows the new routes, so an
// account that never calls them must get the bytes it gets today. The
// expected text is written out by hand: field names, order and the absence of
// anything new are the point.
func TestAccountsThatNeverUseTheNewRoutesSeeIdenticalAnswers(t *testing.T) {
	h := newSyncHarness(t)
	// Someone else on the server does use them.
	other := h.newTenant()
	_, agent := other.mustAllowAgent(other.desk, "Work laptop")
	other.mustEntitlement(agent)
	other.mustRotate(other.desk, newPlusCredential("a"))

	expect := func(step string, status int, want string) {
		t.Helper()
		response, body := h.raw("GET", h.http.URL+"/v1/entitlement", h.desk, nil, "")
		if response.StatusCode != status || string(body) != want+"\n" {
			t.Fatalf("%s: %d\ngot  %swant %s", step, response.StatusCode, body, want)
		}
	}
	u := h.user(h.desk)
	const format = `{"user_id":"%s","status":"%s","plan_id":"test","plan_name":"Dev","allowance_units":500,"used_units":%d,"remaining_units":%d,` +
		`"warn_at_percent":80,"cycle_ends_at":"2026-10-11T12:00:00Z","gateway":{"provider":"openrouter","api_key":"%s",` +
		`"models":{"default":"google/gemini-2.5-flash","fast":"google/gemini-2.5-flash-lite"}},` +
		`"limits":{"warn_at_percent":80,"max_turns_per_session":50,"vault_quota_bytes":209715200},` +
		`"vault":{"quota_bytes":209715200,"used_bytes":0,"status":"active","lapsed_at":null}}`
	expect("fresh", 200, fmt.Sprintf(format, u.ID, "active", 0, 500, u.Gateway.Secret))
	h.mustSpend(u.Gateway.Hash, 1.25)
	h.clock = h.clock.Add(time.Minute)
	expect("after spending", 200, fmt.Sprintf(format, u.ID, "active", 125, 375, u.Gateway.Secret))
	h.mustSpend(u.Gateway.Hash, 4)
	h.clock = h.clock.Add(time.Minute)
	expect("exhausted", 200, fmt.Sprintf(format, u.ID, "exhausted", 525, 0, u.Gateway.Secret))
	if status, _ := h.call("POST", "/v1/disconnect", h.desk, nil); status != http.StatusNoContent {
		t.Fatalf("disconnect: %d", status)
	}
	expect("disconnected", 403, `{"code":"revoked","error":"Your Thock Plus access was turned off. Your own agent still works from the Agent panel."}`)
}

// --- step 8 ---

func TestAfterARotationTheOldCredentialOpensNothing(t *testing.T) {
	h := newSyncHarness(t)
	h.mustUpload("notes/a.md", 0, "alpha")
	next := newPlusCredential("b")
	h.mustRotate(h.desk, next)
	unknown := newPlusCredential("0")

	for _, pattern := range protectedRoutes(authUser, authVault, authAgent) {
		t.Run(pattern, func(t *testing.T) {
			method, path := concretePath(pattern)
			got, gotBody := h.raw(method, h.http.URL+path, h.desk, []byte("{}"), "application/json")
			_, wantBody := h.raw(method, h.http.URL+path, unknown, []byte("{}"), "application/json")
			if got.StatusCode != http.StatusUnauthorized || !bytes.Equal(gotBody, wantBody) {
				t.Fatalf("old credential: %d %s, unknown: %s", got.StatusCode, gotBody, wantBody)
			}
		})
	}
	status, vault := h.call("GET", "/v1/vault", next, nil)
	if status != http.StatusOK || vault["file_count"].(float64) != 1 {
		t.Fatalf("the refusals should have changed nothing: %d %v", status, vault)
	}
}

func TestTheRotatedCredentialOpensWhatTheOldOneDid(t *testing.T) {
	h := newHarness(t)
	for _, pattern := range protectedRoutes(authUser, authVault) {
		t.Run(pattern, func(t *testing.T) {
			// Two accounts in the same state, one of them rotated: the calls
			// change things, so each route gets a fresh pair.
			answers := []string{}
			for _, rotated := range []bool{false, true} {
				credential, _ := h.connect(h.invite())
				if status, body := h.call("POST", "/v1/vault", credential, map[string]any{"device_name": "Mac", "key_check": testKeyCheck}); status != http.StatusOK {
					t.Fatalf("vault: %d %v", status, body)
				}
				if rotated {
					next, err := randomToken(32)
					if err != nil {
						t.Fatal(err)
					}
					h.mustRotate(credential, "tpk_"+next)
					credential = "tpk_" + next
				}
				method, path := concretePath(pattern)
				status, body := h.call(method, path, credential, map[string]any{})
				if status == http.StatusUnauthorized {
					t.Fatalf("rotated %v: %d %v", rotated, status, body)
				}
				answer := fmt.Sprint(status)
				if status >= 400 {
					answer = fmt.Sprint(status, body["code"], body["error"])
				}
				answers = append(answers, answer)
			}
			if answers[0] != answers[1] {
				t.Fatalf("before a rotation %s, after it %s", answers[0], answers[1])
			}
		})
	}
}

func TestRotatingToTheSameCredentialChangesNothing(t *testing.T) {
	h := newSyncHarness(t)
	// To the one it already has: how an app asks whether the route exists.
	h.mustRotate(h.desk, h.desk)
	h.mustEntitlement(h.desk)

	next := newPlusCredential("c")
	h.mustRotate(h.desk, next)
	before := h.user(next)
	h.mustRotate(next, next)
	if after := h.user(next); after != before {
		t.Fatalf("the account changed: %+v, was %+v", after, before)
	}
	// A retry with the old credential is refused like any other use of it.
	if status, body := h.rotate(h.desk, next); status != http.StatusUnauthorized {
		t.Fatalf("a retry with the old credential: %d %v", status, body)
	}
	h.mustEntitlement(next)
}

func TestOnlyThePlusCredentialRotates(t *testing.T) {
	h := newSyncHarness(t)
	_, agent := h.mustAllowAgent(h.desk, "Work laptop")
	for name, token := range map[string]string{"phone": h.phone, "agent": agent, "admin": "admin-secret", "none": ""} {
		if status, body := h.rotate(token, newPlusCredential("d")); status != http.StatusUnauthorized || body["code"] != "unauthorized" {
			t.Errorf("rotation with the %s credential: %d %v", name, status, body)
		}
	}
	h.mustEntitlement(h.desk)
}

func TestRotationChecksTheNewHash(t *testing.T) {
	h := newSyncHarness(t)
	other := h.newTenant()
	_, agent := h.mustAllowAgent(h.desk, "Work laptop")
	valid := hashCredential(newPlusCredential("e"))
	for _, hash := range []any{nil, "", 7, newPlusCredential("e"), valid[:63], valid + "0", strings.ToUpper(valid), valid + "\n", strings.Repeat("g", 64)} {
		status, body := h.call("POST", "/v1/credential/rotate", h.desk, map[string]any{"new_credential_hash": hash})
		if status != http.StatusBadRequest || body["code"] != "bad_request" {
			t.Errorf("hash %q: %d %v", hash, status, body)
		}
	}
	// Becoming a credential that opens something else already.
	for name, taken := range map[string]string{"another account": other.desk, "the phone": h.phone, "an agent": agent} {
		status, body := h.rotate(h.desk, taken)
		if status != http.StatusConflict || body["code"] != "credential_in_use" {
			t.Errorf("the hash of %s: %d %v", name, status, body)
		}
	}
	h.mustEntitlement(h.desk)
	h.mustEntitlement(other.desk)
}

func TestRotationLeavesTheAccountAsItWas(t *testing.T) {
	h := newSyncHarness(t)
	h.mustUpload("notes/a.md", 0, "alpha")
	phoneKey := grantedKey(h.mustGrant(h.phone))
	if status, body := h.write("11111111-2222-3333-4444-555555555555", "notes/a.md", 1, "queued"); status != http.StatusCreated {
		t.Fatalf("write: %d %v", status, body)
	}
	_, agent := h.mustAllowAgent(h.desk, "Work laptop")
	agentKey := grantedKey(h.mustEntitlement(agent))
	deskKey := grantedKey(h.mustEntitlement(h.desk))
	counting := h.countGatewayCalls()

	next := newPlusCredential("f")
	h.mustRotate(h.desk, next)
	h.desk = next

	if got := grantedKey(h.mustEntitlement(next)); got != deskKey {
		t.Fatal("the gateway key should be the same")
	}
	if grantedKey(h.mustEntitlement(agent)) != agentKey || len(h.agents(next)) != 1 {
		t.Fatal("agent credentials should survive a rotation")
	}
	if grantedKey(h.mustGrant(h.phone)) != phoneKey {
		t.Fatal("the phone should keep its pairing and its key")
	}
	if len(counting.calls) != 0 {
		t.Fatalf("a rotation is no business of the gateway: %v", counting.calls)
	}
	if status, body := h.call("GET", "/v1/vault", next, nil); status != http.StatusOK || body["vault_id"] != h.vault {
		t.Fatalf("the vault: %d %v", status, body)
	}

	// The queue drains, the vault publishes, and the phone goes on writing.
	status, body := h.call("GET", "/v1/vault/writes?after=0", next, nil)
	if status != http.StatusOK || len(body["writes"].([]any)) != 1 {
		t.Fatalf("the phone's queue: %d %v", status, body)
	}
	if version := h.mustUpload("notes/a.md", 1, "alpha and queued"); version != 2 {
		t.Fatalf("version after the rotation: %d", version)
	}
	if status, body := h.call("POST", "/v1/vault/writes/ack", next, map[string]any{"through_seq": 1}); status != http.StatusOK {
		t.Fatalf("ack: %d %v", status, body)
	}
	if files := h.files(h.phone, "")["files"].([]any); len(files) != 1 || files[0].(map[string]any)["version"].(float64) != 2 {
		t.Fatalf("the phone's next pull: %v", files)
	}
	if status, body := h.write("21111111-2222-3333-4444-555555555555", "notes/a.md", 2, "more"); status != http.StatusCreated {
		t.Fatalf("the phone's next write: %d %v", status, body)
	}
}

func TestOneOfTwoRotationsWins(t *testing.T) {
	h := newHarness(t)
	owner, _ := h.connect(h.invite())
	u := h.user(owner)
	ctx := context.Background()
	winner, loser := newPlusCredential("1"), newPlusCredential("2")
	h.mustRotate(owner, winner)
	// Requests let in with the old credential just before the rotation above.
	if err := h.server.store.rotateCredential(ctx, u.ID, u.CredentialHash, hashCredential(loser)); err != errNotFound {
		t.Fatalf("a rotation from a hash that is no longer current: %v", err)
	}
	late := agentCredential{ID: "0123456789abcdef", UserID: u.ID, Name: "Late", CreatedAt: h.clock}
	if err := h.server.store.createAgent(ctx, u.CredentialHash, late, hashCredential("tpa_late")); err != errNotFound {
		t.Fatalf("an agent credential made with a hash that is no longer current: %v", err)
	}
	h.mustEntitlement(winner)
	h.mustBeUnauthorized("the loser", "GET", "/v1/entitlement", loser)
}
