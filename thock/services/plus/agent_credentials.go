package main

import (
	"context"
	"encoding/json"
	"errors"
	"math"
	"net/http"
	"regexp"
	"strings"
	"time"
	"unicode"
	"unicode/utf8"

	"github.com/jackc/pgx/v5"
)

// Credentials for the Thock Agent only (thock/specs/v65-vault-owner.md §7.8).
// The account's owner makes one for a computer that edits a copy of the vault;
// it opens GET /v1/entitlement and its own removal, and nothing else.
//
// What keeps it that way is where it is looked up: resolveAgent is the only
// reader of agent_credentials by credential, and withAgent its only entry.
// Never add it to resolvePrincipal, withUser or any other shared lookup.

const (
	agentCredentialPrefix = "tpa_"
	// Every credential can hold a gateway key capped at a whole allowance, so
	// this also bounds what the keys could spend while nothing enforces the pool.
	maxAgentCredentials = 16
	maxAgentNameRunes   = 100
)

var (
	hex16                  = regexp.MustCompile(`^[0-9a-f]{16}$`)
	errTooManyAgents       = errors.New("too many agent credentials")
	errAgentCredentialGone = refuse(http.StatusUnauthorized, "unauthorized", "This computer can't use the Thock Agent anymore. Allow it again on the computer that owns the vault.")
)

type agentCredential struct {
	ID     string
	UserID string
	Name   string
	// Empty until its first use.
	Gateway          gatewayKey
	UsageBaselineUSD float64
	CreatedAt        time.Time
	LastUsedAt       *time.Time
}

// --- the credential's own two routes ---

// resolveAgent maps an agent credential to its row and account. Callers are
// withAgent and, to look again under syncMu, the two handlers behind it.
func (s *server) resolveAgent(ctx context.Context, credential string) (agentCredential, user, error) {
	agent, err := s.store.agentByCredential(ctx, hashCredential(credential))
	if errors.Is(err, errNotFound) {
		return agentCredential{}, user{}, errAgentCredentialGone
	}
	if err != nil {
		return agentCredential{}, user{}, err
	}
	u, err := s.store.userByID(ctx, agent.UserID)
	if err != nil {
		return agentCredential{}, user{}, err
	}
	if u.Status == userRevoked {
		return agentCredential{}, user{}, refuse(http.StatusForbidden, "revoked", revokedMessage)
	}
	return agent, u, nil
}

func (s *server) withAgent(next func(w http.ResponseWriter, r *http.Request, credential string)) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		credential, ok := bearer(r)
		if !ok {
			writeError(w, http.StatusUnauthorized, "This request needs a Thock Agent credential.")
			return
		}
		if _, _, err := s.resolveAgent(r.Context(), credential); err != nil {
			writeAgentLookupError(w, err)
			return
		}
		next(w, r, credential)
	}
}

func writeAgentLookupError(w http.ResponseWriter, err error) {
	var refusal *refusalError
	if errors.As(err, &refusal) {
		writeErrorCode(w, refusal.status, refusal.code, refusal.message)
		return
	}
	logf("error: looking up an agent credential: %v", err)
	writeError(w, http.StatusInternalServerError, "Couldn't check your connection right now. Try again.")
}

// withUserOrAgent serves the one route both kinds of credential open, each
// through its own lookup.
func (s *server) withUserOrAgent(forUser func(http.ResponseWriter, *http.Request, user), forAgent func(http.ResponseWriter, *http.Request, string)) http.HandlerFunc {
	userHandler, agentHandler := s.withUser(forUser), s.withAgent(forAgent)
	return func(w http.ResponseWriter, r *http.Request) {
		if credential, ok := bearer(r); ok && strings.HasPrefix(credential, agentCredentialPrefix) {
			agentHandler(w, r)
			return
		}
		userHandler(w, r)
	}
}

// handleAgentEntitlement answers like the desk's entitlement, with the
// credential's own gateway key and without the vault.
func (s *server) handleAgentEntitlement(w http.ResponseWriter, r *http.Request, credential string) {
	s.syncMu.Lock()
	defer s.syncMu.Unlock()
	// The credential may have been ended, or the account revoked, while this
	// request waited. Both revoke keys under the same lock, so looking again
	// here is what stops it from minting a key nobody will revoke.
	agent, u, err := s.resolveAgent(r.Context(), credential)
	if err != nil {
		writeAgentLookupError(w, err)
		return
	}
	if err := s.store.touchAgent(r.Context(), agent.ID, s.now()); err != nil {
		logf("warning: recording the last use of agent credential %s: %v", agent.ID, err)
	}
	if agent.Gateway.Hash == "" {
		agent.Gateway, err = s.mintAgentKey(r.Context(), u, agent.ID)
		if errors.Is(err, errPlanMissing) {
			writeError(w, http.StatusServiceUnavailable, "Your plan isn't configured right now. Try again later.")
			return
		}
		if err != nil {
			logf("error: minting a key for agent credential %s: %v", agent.ID, err)
			writeError(w, http.StatusBadGateway, "Couldn't set up your agent's access right now. Try again in a minute.")
			return
		}
	}
	entitlement, err := s.allowanceLoop(r.Context(), u)
	if err != nil {
		writeEntitlementError(w, u.ID, err)
		return
	}
	entitlement.Vault = nil
	entitlement.Gateway.APIKey = agent.Gateway.Secret
	writeJSON(w, http.StatusOK, entitlement)
}

func (s *server) handleAgentDeleteSelf(w http.ResponseWriter, r *http.Request, credential string) {
	s.syncMu.Lock()
	defer s.syncMu.Unlock()
	agent, _, err := s.resolveAgent(r.Context(), credential)
	if err != nil {
		writeAgentLookupError(w, err)
		return
	}
	s.answerAgentEnd(w, r, agent)
}

// --- the owner's routes ---

type agentCredentialResponse struct {
	ID         string     `json:"id"`
	Name       string     `json:"name"`
	CreatedAt  time.Time  `json:"created_at"`
	LastUsedAt *time.Time `json:"last_used_at"`
}

func toAgentCredentialResponse(a agentCredential) agentCredentialResponse {
	return agentCredentialResponse{ID: a.ID, Name: a.Name, CreatedAt: a.CreatedAt, LastUsedAt: a.LastUsedAt}
}

type createdAgentCredentialResponse struct {
	agentCredentialResponse
	// Only ever sent here; the store keeps its hash.
	Credential string `json:"credential"`
}

// validateAgentName keeps out what could break or disguise the line the name
// is later shown on: control characters, line separators and direction overrides.
// A name that is refused comes back empty, with the sentence to answer.
func validateAgentName(raw string) (name, refusal string) {
	name = strings.TrimSpace(raw)
	if name == "" {
		return "", "Give this computer a name."
	}
	if utf8.RuneCountInString(name) > maxAgentNameRunes {
		return "", "That computer name is too long. Keep it under 100 characters."
	}
	for _, r := range name {
		if unicode.IsControl(r) || unicode.In(r, unicode.Zl, unicode.Zp, unicode.Bidi_Control) {
			return "", "That computer name has characters that can't be shown. Use another one."
		}
	}
	return name, ""
}

func (s *server) handleAgentCreate(w http.ResponseWriter, r *http.Request, u user) {
	var request struct {
		Name string `json:"name"`
	}
	if err := json.NewDecoder(http.MaxBytesReader(w, r.Body, 1<<16)).Decode(&request); err != nil {
		writeError(w, http.StatusBadRequest, "The request wasn't readable.")
		return
	}
	name, refusal := validateAgentName(request.Name)
	if refusal != "" {
		writeError(w, http.StatusBadRequest, refusal)
		return
	}
	id, idErr := randomToken(8)
	secret, secretErr := randomToken(32)
	if err := errors.Join(idErr, secretErr); err != nil {
		logf("error: making an agent credential: %v", err)
		writeError(w, http.StatusInternalServerError, "Couldn't allow that computer. Try again.")
		return
	}
	credential := agentCredentialPrefix + secret
	agent := agentCredential{ID: id, UserID: u.ID, Name: name, CreatedAt: s.now().UTC()}
	err := s.store.createAgent(r.Context(), u.CredentialHash, agent, hashCredential(credential))
	switch {
	case errors.Is(err, errNotFound):
		writeUnknownCredential(w)
	case errors.Is(err, errTooManyAgents):
		writeErrorCode(w, http.StatusConflict, "too_many_agents", "Too many computers can already use the Thock Agent. Turn it off for one of them first.")
	case err != nil:
		logf("error: saving an agent credential for %s: %v", u.ID, err)
		writeError(w, http.StatusInternalServerError, "Couldn't allow that computer. Try again.")
	default:
		writeJSON(w, http.StatusCreated, createdAgentCredentialResponse{
			agentCredentialResponse: toAgentCredentialResponse(agent),
			Credential:              credential,
		})
	}
}

func (s *server) handleAgentList(w http.ResponseWriter, r *http.Request, u user) {
	agents, err := s.store.listAgents(r.Context(), u.ID)
	if err != nil {
		logf("error: listing the agent credentials of %s: %v", u.ID, err)
		writeError(w, http.StatusInternalServerError, "Couldn't read which computers can use the Thock Agent. Try again.")
		return
	}
	listed := make([]agentCredentialResponse, 0, len(agents))
	for _, agent := range agents {
		listed = append(listed, toAgentCredentialResponse(agent))
	}
	writeJSON(w, http.StatusOK, map[string]any{"agent_credentials": listed})
}

func (s *server) handleAgentDelete(w http.ResponseWriter, r *http.Request, u user) {
	s.syncMu.Lock()
	defer s.syncMu.Unlock()
	err := errNotFound
	var agent agentCredential
	if id := r.PathValue("id"); hex16.MatchString(id) {
		agent, err = s.store.agentByID(r.Context(), u.ID, id)
	}
	if errors.Is(err, errNotFound) {
		writeError(w, http.StatusNotFound, "That computer isn't using the Thock Agent.")
		return
	}
	if err != nil {
		logf("error: reading an agent credential of %s: %v", u.ID, err)
		writeError(w, http.StatusInternalServerError, "Couldn't turn the Thock Agent off for that computer. Try again.")
		return
	}
	s.answerAgentEnd(w, r, agent)
}

func (s *server) answerAgentEnd(w http.ResponseWriter, r *http.Request, agent agentCredential) {
	// Seen through even if the caller hangs up: stopping between the gateway
	// and the database would leave a row whose key is already gone.
	ctx, cancel := context.WithTimeout(context.WithoutCancel(r.Context()), 45*time.Second)
	defer cancel()
	if err := s.endAgentLocked(ctx, agent); err != nil {
		logf("error: ending agent credential %s of user %s: %v", agent.ID, agent.UserID, err)
		writeError(w, http.StatusBadGateway, "Couldn't fully turn the Thock Agent off for that computer. Try again in a minute.")
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

// --- keys ---

// mintAgentKey gives an agent credential its own key. Callers hold syncMu, so
// two first uses can't both mint.
func (s *server) mintAgentKey(ctx context.Context, u user, agentID string) (gatewayKey, error) {
	key, err := s.mintExtraKey(ctx, u, "agent-"+agentID)
	if err != nil {
		return gatewayKey{}, err
	}
	if err := s.store.setAgentKey(ctx, agentID, key); err != nil {
		s.revokeOrphanKey(u.ID, key)
		return gatewayKey{}, err
	}
	return key, nil
}

// endAgentLocked ends a credential and its gateway key. The credential stops
// working first, whatever the gateway says next. When the gateway fails, the
// row stays, still listed and its spend still counted, so the owner can
// retry. What the key spent this cycle stays in the pool, as it does for a
// departing phone. Callers hold syncMu.
func (s *server) endAgentLocked(ctx context.Context, agent agentCredential) error {
	if err := s.store.disableAgent(ctx, agent.ID); err != nil {
		return err
	}
	carriedUSD := 0.0
	if agent.Gateway.Hash != "" {
		usage, err := s.gateway.usage(ctx, agent.Gateway.Hash)
		switch {
		case errors.Is(err, errGatewayKeyGone):
			logf("warning: the key of agent credential %s was already gone at the gateway; its spend is not counted this cycle", agent.ID)
		case err != nil:
			return err
		default:
			carriedUSD = math.Max(0, usage-agent.UsageBaselineUSD)
		}
		if err := s.gateway.revoke(ctx, agent.Gateway.Hash); err != nil {
			return err
		}
	}
	return s.store.deleteAgent(ctx, agent, carriedUSD)
}

// revokeAgentKeysLocked deletes the keys of an account that is being revoked.
// The rows stay, so their credentials get the refusal the account's own gets.
// Each key is forgotten at once, so a retry doesn't delete it twice.
func (s *server) revokeAgentKeysLocked(ctx context.Context, userID string) error {
	agents, err := s.store.listAgents(ctx, userID)
	if err != nil {
		return err
	}
	for _, agent := range agents {
		if agent.Gateway.Hash == "" {
			continue
		}
		if err := s.gateway.revoke(ctx, agent.Gateway.Hash); err != nil {
			return err
		}
		if err := s.store.clearAgentKey(ctx, agent.ID); err != nil {
			return err
		}
	}
	return nil
}

// --- store ---

const agentColumns = `id, user_id, name, gateway_key_hash, gateway_key_secret, gateway_limit_usd, usage_baseline_usd, created_at, last_used_at`

func scanAgent(row pgx.Row) (agentCredential, error) {
	var a agentCredential
	err := row.Scan(&a.ID, &a.UserID, &a.Name, &a.Gateway.Hash, &a.Gateway.Secret, &a.Gateway.LimitUSD,
		&a.UsageBaselineUSD, &a.CreatedAt, &a.LastUsedAt)
	if errors.Is(err, pgx.ErrNoRows) {
		return agentCredential{}, errNotFound
	}
	a.CreatedAt = a.CreatedAt.UTC()
	if a.LastUsedAt != nil {
		at := a.LastUsedAt.UTC()
		a.LastUsedAt = &at
	}
	return a, err
}

// createAgent stores a new credential for the account whose Plus credential
// has ownerHash. The account's row is locked, so the count holds against a
// second request, and a rotation or a revocation that got there first wins:
// errNotFound.
func (s *store) createAgent(ctx context.Context, ownerHash string, a agentCredential, credentialHash string) error {
	return pgx.BeginFunc(ctx, s.pool, func(tx pgx.Tx) error {
		var userID string
		err := tx.QueryRow(ctx, "select id from users where id = $1 and credential_hash = $2 and status = $3 for update",
			a.UserID, ownerHash, string(userActive)).Scan(&userID)
		if errors.Is(err, pgx.ErrNoRows) {
			return errNotFound
		}
		if err != nil {
			return err
		}
		var count int
		if err := tx.QueryRow(ctx, "select count(*) from agent_credentials where user_id = $1", userID).Scan(&count); err != nil {
			return err
		}
		if count >= maxAgentCredentials {
			return errTooManyAgents
		}
		_, err = tx.Exec(ctx, "insert into agent_credentials (id, user_id, name, credential_hash, created_at) values ($1, $2, $3, $4, $5)",
			a.ID, userID, a.Name, credentialHash, a.CreatedAt)
		return err
	})
}

func (s *store) agentByCredential(ctx context.Context, hash string) (agentCredential, error) {
	return scanAgent(s.pool.QueryRow(ctx, "select "+agentColumns+" from agent_credentials where credential_hash = $1", hash))
}

func (s *store) agentByID(ctx context.Context, userID, id string) (agentCredential, error) {
	return scanAgent(s.pool.QueryRow(ctx, "select "+agentColumns+" from agent_credentials where user_id = $1 and id = $2", userID, id))
}

func (s *store) listAgents(ctx context.Context, userID string) ([]agentCredential, error) {
	rows, err := s.pool.Query(ctx, "select "+agentColumns+" from agent_credentials where user_id = $1 order by created_at, id", userID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var agents []agentCredential
	for rows.Next() {
		a, err := scanAgent(rows)
		if err != nil {
			return nil, err
		}
		agents = append(agents, a)
	}
	return agents, rows.Err()
}

func (s *store) touchAgent(ctx context.Context, id string, at time.Time) error {
	_, err := s.pool.Exec(ctx, "update agent_credentials set last_used_at = $2 where id = $1", id, at)
	return err
}

// setAgentKey records a freshly minted key, which has spent nothing yet.
// errNotFound when the credential is gone or already holds a key: the
// caller's key lost and must be revoked.
func (s *store) setAgentKey(ctx context.Context, id string, key gatewayKey) error {
	tag, err := s.pool.Exec(ctx, `update agent_credentials set
		gateway_key_hash = $2, gateway_key_secret = $3, gateway_limit_usd = $4, usage_baseline_usd = 0
		where id = $1 and gateway_key_hash = '' and credential_hash is not null`,
		id, key.Hash, key.Secret, key.LimitUSD)
	if err != nil {
		return err
	}
	if tag.RowsAffected() == 0 {
		return errNotFound
	}
	return nil
}

func (s *store) clearAgentKey(ctx context.Context, id string) error {
	_, err := s.pool.Exec(ctx, `update agent_credentials set
		gateway_key_hash = '', gateway_key_secret = '', gateway_limit_usd = 0, usage_baseline_usd = 0 where id = $1`, id)
	return err
}

// disableAgent makes the credential open nothing; the row stays until its
// gateway key is dealt with.
func (s *store) disableAgent(ctx context.Context, id string) error {
	_, err := s.pool.Exec(ctx, "update agent_credentials set credential_hash = null where id = $1", id)
	return err
}

// deleteAgent removes the row and moves what its key spent this cycle onto
// the desk key's side of the sum (see clearPhoneKey).
func (s *store) deleteAgent(ctx context.Context, a agentCredential, carriedUSD float64) error {
	return pgx.BeginFunc(ctx, s.pool, func(tx pgx.Tx) error {
		tag, err := tx.Exec(ctx, "delete from agent_credentials where id = $1", a.ID)
		if err != nil || tag.RowsAffected() == 0 || a.Gateway.Hash == "" {
			return err
		}
		_, err = tx.Exec(ctx, "update users set usage_baseline_usd = usage_baseline_usd - $2, last_sync_at = 'epoch' where id = $1",
			a.UserID, carriedUSD)
		return err
	})
}
