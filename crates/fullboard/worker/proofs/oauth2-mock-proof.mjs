// OAuth2/OIDC mock provider proof.
//
// Boots the built Worker in Miniflare with the development-only fake
// authorization server enabled and drives its full protocol surface:
// discovery, code + PKCE (S256 and plain), refresh rotation, RS256 ID token
// verification through JWKS, state/nonce mismatch detection, invalid clients,
// expired codes and access tokens, provider-specific response shapes and the
// production gate.
//
// Build the Worker first:
//
//   cd crates/fullboard/worker
//   RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
//     worker-build --profile worker --out-dir build -- --locked
//
// Then run:
//
//   node crates/fullboard/worker/proofs/oauth2-mock-proof.mjs \
//     crates/fullboard/worker/build /tmp/fullboard-oauth2-mock-state

import assert from "node:assert/strict";
import {
  createHash,
  createPublicKey,
  generateKeyPairSync,
  randomBytes,
  verify as verifySignature,
} from "node:crypto";
import { createRequire } from "node:module";
import { resolve } from "node:path";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error("Usage: node oauth2-mock-proof.mjs <worker bundle directory> <local D1 persistence directory>");
}

const require = createRequire(new URL("../package.json", import.meta.url));
const { Miniflare, Log, LogLevel, convertV4MiniflareOptions } = require("miniflare");

const origin = "http://127.0.0.1";
const prefix = "/v1/mock/tests/general/oauth2";
const callback = "http://localhost/oauth2/proof-callback";
const key = "synthetic-oauth2-mock-proof-key";
const passed = [];
const ok = (name) => {
  passed.push(name);
  console.log(`ok oauth2-mock-proof:${name}`);
};

const { privateKey } = generateKeyPairSync("rsa", { modulusLength: 2048 });
const privateJwk = privateKey.export({ format: "jwk" });

function runtime(environment, persist = dataDirectory) {
  return new Miniflare(
    convertV4MiniflareOptions({
      host: "127.0.0.1",
      port: 0,
      modules: [
        { type: "ESModule", path: resolve(bundle, "index.js") },
        { type: "CompiledWasm", path: resolve(bundle, "index_bg.wasm") },
      ],
      modulesRoot: resolve(bundle),
      compatibilityDate: "2026-11-19",
      compatibilityFlags: ["enable_ctx_exports"],
      d1Databases: { PLATFORM: "00000000-0000-0000-0000-000000000000" },
      resourcePersistencePath: resolve(persist),
      durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
      r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
      bindings: {
        APP_LOCALE: "en",
        APP_STORAGE_ANTIVIRUS: "disabled",
        _APP_ENV: environment,
        _APP_OPENSSL_KEY_CURRENT: "1",
        _APP_OPENSSL_KEY_V1: key,
        _APP_MOCK_OIDC_PRIVATE_JWK: JSON.stringify(privateJwk),
      },
      log: new Log(LogLevel.ERROR),
    }),
  );
}

function query(values) {
  const search = new URLSearchParams();
  for (const [name, value] of Object.entries(values)) {
    if (value !== undefined && value !== null && value !== "") search.append(name, value);
  }
  return search.toString();
}

async function call(runtime, path, init = {}) {
  const response = await runtime.dispatchFetch(origin + path, { redirect: "manual", ...init });
  const body = await response.text();
  let json = null;
  try {
    json = JSON.parse(body);
  } catch {
    // HTML and form-encoded responses are checked as text.
  }
  return { response, status: response.status, headers: response.headers, body, json };
}

function form(values) {
  return {
    method: "POST",
    headers: { "content-type": "application/x-www-form-urlencoded" },
    body: query(values),
  };
}

function location(result) {
  const value = result.headers.get("location");
  assert.ok(value, `expected a Location header, got ${result.status} ${result.body}`);
  return new URL(value);
}

function base64url(bytes) {
  return Buffer.from(bytes).toString("base64url");
}

function verifier() {
  return base64url(randomBytes(48));
}

function challenge(verifier) {
  return base64url(createHash("sha256").update(verifier).digest());
}

function authorize(runtime, { oidc = true, provider, state, nonce, verifier: value, method, extra = {} }) {
  const path = `${prefix}/${oidc ? "oidc/" : ""}authorize?${query({
    response_type: "code",
    client_id: "mock",
    redirect_uri: callback,
    scope: "openid profile email",
    state,
    nonce,
    provider,
    code_challenge: value ? (method === "plain" ? value : challenge(value)) : undefined,
    code_challenge_method: value ? (method ?? "S256") : undefined,
    ...extra,
  })}`;
  return call(runtime, path);
}

function codeFrom(result) {
  const target = location(result);
  assert.equal(target.origin + target.pathname, callback, "authorization must return to the registered callback");
  const code = target.searchParams.get("code");
  assert.ok(code, "authorization response must carry a code");
  return { code, state: target.searchParams.get("state"), target };
}

function exchange(runtime, { oidc = true, code, verifier: value, provider, secret = "123456", redirect = callback, extra = {} }) {
  return call(
    runtime,
    `${prefix}/${oidc ? "oidc/" : ""}token`,
    form({
      grant_type: "authorization_code",
      client_id: "mock",
      client_secret: secret,
      redirect_uri: redirect,
      code,
      code_verifier: value,
      provider,
      ...extra,
    }),
  );
}

function userinfo(runtime, { oidc = true, access, queryToken }) {
  return call(runtime, `${prefix}/${oidc ? "oidc/" : ""}userinfo${queryToken ? `?access_token=${encodeURIComponent(queryToken)}` : ""}`, {
    headers: access ? { authorization: `Bearer ${access}` } : {},
  });
}

function decodeJwt(token) {
  const [header, payload, signature] = token.split(".");
  assert.ok(header && payload && signature, "expected a three-part JWT");
  return {
    header: JSON.parse(Buffer.from(header, "base64url").toString("utf8")),
    claims: JSON.parse(Buffer.from(payload, "base64url").toString("utf8")),
    message: Buffer.from(`${header}.${payload}`),
    signature: Buffer.from(signature, "base64url"),
  };
}

function checkState(target, expected) {
  const state = target.searchParams.get("state");
  if (state !== expected) throw new Error(`OAuth2 state mismatch: expected ${expected}, got ${state}`);
  return state;
}

function checkNonce(claims, expected) {
  if (claims.nonce !== expected) throw new Error(`OIDC nonce mismatch: expected ${expected}, got ${claims.nonce}`);
  return claims.nonce;
}

function publicKeyFromJwks(jwks) {
  const key = jwks.keys[0];
  return createPublicKey({ key: { kty: key.kty, n: key.n, e: key.e }, format: "jwk" });
}

function verifyIdToken(token, publicKey, { issuer, audience, nonce }) {
  const decoded = decodeJwt(token);
  assert.equal(decoded.header.alg, "RS256");
  assert.equal(decoded.header.typ, "JWT");
  assert.match(decoded.header.kid, /^[0-9a-f]{16}$/);
  assert.ok(verifySignature("RSA-SHA256", decoded.message, publicKey, decoded.signature), "ID token signature");
  assert.equal(decoded.claims.iss, issuer);
  assert.equal(decoded.claims.aud, audience);
  assert.ok(decoded.claims.exp > Math.floor(Date.now() / 1000));
  if (nonce !== undefined) checkNonce(decoded.claims, nonce);
  return decoded;
}

const main = runtime("development");
const production = runtime("production", `${dataDirectory}-production`);

try {
  // -------------------------------------------------------------------------
  // Legacy PHP-fixture endpoints stay byte-compatible
  // -------------------------------------------------------------------------
  const legacyToken = await call(
    main,
    `${prefix}/token?client_id=1&client_secret=123456&code=abcdef`,
  );
  assert.equal(legacyToken.status, 200);
  assert.deepEqual(legacyToken.json, { access_token: "123456", refresh_token: "tuvwxyz", expires_in: 14400 });
  const legacyRefresh = await call(
    main,
    `${prefix}/token?client_id=1&client_secret=123456&grant_type=refresh_token&refresh_token=tuvwxyz`,
  );
  assert.equal(legacyRefresh.status, 200);
  assert.equal(legacyRefresh.json.access_token, "refreshed-123456");
  const legacyUser = await call(main, `${prefix}/user?token=123456`);
  assert.equal(legacyUser.status, 200);
  assert.equal(legacyUser.json.email, "useroauth@localhost.test");
  const legacyPhoto = await call(main, `${prefix}/photo`);
  assert.equal(legacyPhoto.status, 200);
  assert.match(legacyPhoto.headers.get("content-type") ?? "", /image\/png/);
  ok("legacy-oauth2-fixtures");

  const legacyIdToken = await call(
    main,
    `${prefix}/id-token?${query({ claims: JSON.stringify({ iss: "https://localhost/v1/mock", aud: "mock", sub: "legacy", exp: Math.floor(Date.now() / 1000) + 300 }) })}`,
  );
  assert.equal(legacyIdToken.status, 200);
  verifyIdToken(legacyIdToken.json.token, publicKey, { issuer: "https://localhost/v1/mock", audience: "mock" });
  ok("legacy-id-token");

  // -------------------------------------------------------------------------
  // Discovery and JWKS
  // -------------------------------------------------------------------------
  const discovery = await call(main, `${prefix}/.well-known/openid-configuration`);
  assert.equal(discovery.status, 200);
  assert.equal(discovery.json.issuer, origin);
  assert.equal(discovery.json.authorization_endpoint, `${origin}${prefix}/oidc/authorize`);
  assert.equal(discovery.json.token_endpoint, `${origin}${prefix}/oidc/token`);
  assert.equal(discovery.json.userinfo_endpoint, `${origin}${prefix}/oidc/userinfo`);
  assert.equal(discovery.json.jwks_uri, `${origin}${prefix}/jwks`);
  assert.deepEqual(discovery.json.code_challenge_methods_supported, ["S256", "plain"]);
  assert.deepEqual(discovery.json.id_token_signing_alg_values_supported, ["RS256"]);
  assert.ok(discovery.json.token_endpoint_auth_methods_supported.includes("client_secret_basic"));
  ok("oidc-discovery");

  const oauthDiscovery = await call(main, `${prefix}/.well-known/oauth-authorization-server`);
  assert.equal(oauthDiscovery.status, 200);
  assert.equal(oauthDiscovery.json.authorization_endpoint, `${origin}${prefix}/authorize`);
  assert.equal(oauthDiscovery.json.token_endpoint, `${origin}${prefix}/token`);
  assert.equal(oauthDiscovery.json.jwks_uri, `${origin}${prefix}/jwks`);
  ok("oauth2-discovery");

  const jwksResult = await call(main, `${prefix}/jwks`);
  assert.equal(jwksResult.status, 200);
  assert.equal(jwksResult.json.keys.length, 1);
  assert.equal(jwksResult.json.keys[0].kty, "RSA");
  assert.equal(jwksResult.json.keys[0].use, "sig");
  assert.equal(jwksResult.json.keys[0].alg, "RS256");
  assert.equal(jwksResult.json.keys[0].e, "AQAB");
  assert.match(jwksResult.json.keys[0].kid, /^[0-9a-f]{16}$/);
  assert.equal(Buffer.from(jwksResult.json.keys[0].n, "base64url").length, 256);
  const publicKey = publicKeyFromJwks(jwksResult.json);
  ok("jwks");

  // -------------------------------------------------------------------------
  // Authorization code + PKCE S256, ID token, userinfo
  // -------------------------------------------------------------------------
  const codeVerifier = verifier();
  const state = "proof-client-state";
  const nonce = "proof-client-nonce";
  const authorization = authorize(main, { verifier: codeVerifier, state, nonce });
  assert.equal(authorization.status, 302);
  const { code, target } = codeFrom(authorization);
  checkState(target, state);
  assert.equal(target.searchParams.get("nonce"), null, "the nonce must not travel on the callback URL");
  ok("authorize-code-s256");

  const token = await exchange(main, { code, verifier: codeVerifier });
  assert.equal(token.status, 200, token.body);
  assert.equal(token.json.token_type, "Bearer");
  assert.equal(token.json.expires_in, 3600);
  assert.ok(token.json.access_token);
  assert.ok(token.json.refresh_token);
  assert.ok(token.json.id_token);
  assert.equal(token.json.scope, "openid profile email");
  const idToken = verifyIdToken(token.json.id_token, publicKey, { issuer: origin, audience: "mock", nonce });
  assert.equal(idToken.claims.sub, "1");
  assert.equal(idToken.claims.email, "useroauth@localhost.test");
  assert.equal(idToken.claims.email_verified, true);
  ok("id-token-rs256");

  const profile = await userinfo(main, { access: token.json.access_token });
  assert.equal(profile.status, 200);
  assert.equal(profile.json.sub, "1");
  assert.equal(profile.json.name, "User Name");
  assert.equal(profile.json.email, "useroauth@localhost.test");
  assert.equal(profile.json.email_verified, true);
  assert.match(profile.json.picture, /\/oauth2\/photo$/);
  ok("userinfo-bearer");

  const queryProfile = await userinfo(main, { queryToken: token.json.access_token });
  assert.equal(queryProfile.status, 200);
  assert.equal(queryProfile.json.sub, "1");
  ok("userinfo-query-token");

  // -------------------------------------------------------------------------
  // Client authentication variants
  // -------------------------------------------------------------------------
  const basicVerifier = verifier();
  const basicAuthorization = authorize(main, { verifier: basicVerifier, state: "basic-state" });
  const basicCode = codeFrom(basicAuthorization).code;
  const basic = await call(main, `${prefix}/oidc/token`, {
    method: "POST",
    headers: {
      "content-type": "application/x-www-form-urlencoded",
      authorization: `Basic ${Buffer.from("mock:123456").toString("base64")}`,
    },
    body: query({
      grant_type: "authorization_code",
      redirect_uri: callback,
      code: basicCode,
      code_verifier: basicVerifier,
    }),
  });
  assert.equal(basic.status, 200, basic.body);
  assert.ok(basic.json.access_token);
  ok("client-secret-basic");

  const publicVerifier = verifier();
  const publicAuthorization = authorize(main, { verifier: publicVerifier, state: "public-state" });
  const publicCode = codeFrom(publicAuthorization).code;
  const publicToken = await call(
    main,
    `${prefix}/oidc/token`,
    form({
      grant_type: "authorization_code",
      client_id: "mock",
      redirect_uri: callback,
      code: publicCode,
      code_verifier: publicVerifier,
    }),
  );
  assert.equal(publicToken.status, 200, publicToken.body);
  assert.ok(publicToken.json.access_token);
  ok("public-client-pkce");

  const publicWithoutPkce = codeFrom(authorize(main, { state: "public-no-pkce" })).code;
  const publicDenied = await call(
    main,
    `${prefix}/oidc/token`,
    form({
      grant_type: "authorization_code",
      client_id: "mock",
      redirect_uri: callback,
      code: publicWithoutPkce,
    }),
  );
  assert.equal(publicDenied.status, 401);
  assert.equal(publicDenied.json.error, "invalid_client");
  ok("public-client-requires-pkce");

  // -------------------------------------------------------------------------
  // State / nonce mismatch
  // -------------------------------------------------------------------------
  assert.throws(() => checkState(target, "another-state"), /state mismatch/);
  assert.throws(() => checkNonce(idToken.claims, "another-nonce"), /nonce mismatch/);
  ok("state-nonce-mismatch");

  // -------------------------------------------------------------------------
  // Refresh token rotation and refreshed profile
  // -------------------------------------------------------------------------
  const refreshed = await call(
    main,
    `${prefix}/oidc/token`,
    form({
      grant_type: "refresh_token",
      client_id: "mock",
      client_secret: "123456",
      refresh_token: token.json.refresh_token,
    }),
  );
  assert.equal(refreshed.status, 200, refreshed.body);
  assert.notEqual(refreshed.json.access_token, token.json.access_token);
  assert.ok(refreshed.json.refresh_token);
  assert.ok(refreshed.json.id_token);
  const refreshedToken = verifyIdToken(refreshed.json.id_token, publicKey, {
    issuer: origin,
    audience: "mock",
    nonce: undefined,
  });
  assert.equal(refreshedToken.claims.nonce, undefined, "refresh ID tokens must not repeat the nonce");
  const refreshedProfile = await userinfo(main, { access: refreshed.json.access_token });
  assert.equal(refreshedProfile.status, 200);
  assert.match(refreshedProfile.json.picture, /\/oauth2\/photo-refreshed$/);
  ok("refresh-token");

  // -------------------------------------------------------------------------
  // Plain PKCE
  // -------------------------------------------------------------------------
  const plainVerifier = verifier();
  const plainAuthorization = authorize(main, {
    verifier: plainVerifier,
    method: "plain",
    state: "plain-state",
  });
  const plain = codeFrom(plainAuthorization);
  const plainToken = await exchange(main, { code: plain.code, verifier: plainVerifier });
  assert.equal(plainToken.status, 200, plainToken.body);
  ok("authorize-code-pkce-plain");

  // -------------------------------------------------------------------------
  // Invalid client, verifier and redirect
  // -------------------------------------------------------------------------
  const invalidClientAuthorization = authorize(main, { verifier: verifier() });
  const invalidClientCode = codeFrom(invalidClientAuthorization).code;
  const invalidClient = await exchange(main, { code: invalidClientCode, secret: "wrong-secret" });
  assert.equal(invalidClient.status, 401);
  assert.equal(invalidClient.json.error, "invalid_client");
  assert.match(invalidClient.headers.get("www-authenticate") ?? "", /Basic/);
  ok("invalid-client");

  const mismatchAuthorization = authorize(main, { verifier: verifier() });
  const mismatchCode = codeFrom(mismatchAuthorization).code;
  const mismatched = await exchange(main, { code: mismatchCode, verifier: verifier() });
  assert.equal(mismatched.status, 400);
  assert.equal(mismatched.json.error, "invalid_grant");
  assert.match(mismatched.json.error_description, /code_verifier/);
  ok("invalid-pkce-verifier");

  const missingVerifier = await exchange(main, { code: mismatchCode });
  assert.equal(missingVerifier.status, 400);
  assert.equal(missingVerifier.json.error, "invalid_grant");
  ok("missing-pkce-verifier");

  const redirectAuthorization = authorize(main, { verifier: verifier() });
  const redirectCode = codeFrom(redirectAuthorization).code;
  const wrongRedirect = await exchange(main, {
    code: redirectCode,
    verifier: verifier(),
    redirect: "http://localhost/other-callback",
  });
  assert.equal(wrongRedirect.status, 400);
  assert.equal(wrongRedirect.json.error, "invalid_grant");
  ok("redirect-uri-mismatch");

  const redirectAuthorizationAgain = authorize(main, { verifier: verifier() });
  const redirectCodeAgain = codeFrom(redirectAuthorizationAgain).code;
  const missingRedirect = await exchange(main, {
    code: redirectCodeAgain,
    verifier: verifier(),
    redirect: "",
  });
  assert.equal(missingRedirect.status, 400);
  assert.equal(missingRedirect.json.error, "invalid_grant");
  ok("redirect-uri-required");

  const openRedirect = await call(
    main,
    `${prefix}/oidc/authorize?${query({
      response_type: "code",
      client_id: "mock",
      redirect_uri: "https://evil.example/callback",
      state: "open-redirect",
    })}`,
  );
  assert.equal(openRedirect.status, 400);
  assert.equal(openRedirect.json.error, "invalid_request");
  assert.equal(openRedirect.headers.get("location"), null);
  ok("reject-open-redirect");

  // -------------------------------------------------------------------------
  // Expiry
  // -------------------------------------------------------------------------
  const expiredAuthorization = authorize(main, { verifier: verifier(), extra: { code_ttl: "1" } });
  const expiredCode = codeFrom(expiredAuthorization).code;
  await new Promise((resolve) => setTimeout(resolve, 1_200));
  const expired = await exchange(main, { code: expiredCode, verifier: undefined });
  assert.equal(expired.status, 400);
  assert.equal(expired.json.error, "invalid_grant");
  assert.match(expired.json.error_description, /expired/);
  ok("authorization-code-expiry");

  const shortVerifier = verifier();
  const shortAuthorizationAgain = authorize(main, {
    verifier: shortVerifier,
    extra: { access_ttl: "1" },
  });
  const shortCodeAgain = codeFrom(shortAuthorizationAgain).code;
  const shortToken = await exchange(main, { code: shortCodeAgain, verifier: shortVerifier });
  assert.equal(shortToken.status, 200, shortToken.body);
  assert.equal(shortToken.json.expires_in, 1);
  await new Promise((resolve) => setTimeout(resolve, 1_200));
  const expiredAccess = await userinfo(main, { access: shortToken.json.access_token });
  assert.equal(expiredAccess.status, 401);
  assert.equal(expiredAccess.json.error, "invalid_token");
  ok("access-token-expiry");

  // -------------------------------------------------------------------------
  // Provider-specific response shapes
  // -------------------------------------------------------------------------
  const githubVerifier = verifier();
  const githubAuthorization = authorize(main, {
    oidc: false,
    provider: "github",
    verifier: githubVerifier,
    state: "github-state",
  });
  const githubCode = codeFrom(githubAuthorization).code;
  const githubToken = await exchange(main, {
    oidc: false,
    provider: "github",
    code: githubCode,
    verifier: githubVerifier,
  });
  assert.equal(githubToken.status, 200, githubToken.body);
  assert.match(githubToken.headers.get("content-type") ?? "", /application\/x-www-form-urlencoded/);
  const githubForm = new URLSearchParams(githubToken.body);
  assert.ok(githubForm.get("access_token"));
  assert.equal(githubForm.get("token_type"), "bearer");
  assert.equal(githubForm.get("id_token"), null);
  const githubProfile = await userinfo(main, {
    oidc: false,
    access: githubForm.get("access_token"),
  });
  assert.equal(githubProfile.status, 200);
  assert.equal(githubProfile.json.id, 1);
  assert.equal(githubProfile.json.login, "useroauth");
  assert.equal(githubProfile.json.email, "useroauth@localhost.test");
  assert.match(githubProfile.json.avatar_url, /\/oauth2\/photo$/);
  ok("github-form-token-and-profile");

  const githubJsonAuthorization = authorize(main, {
    oidc: false,
    provider: "github",
    verifier: verifier(),
    state: "github-json-state",
  });
  const githubJsonToken = await exchange(main, {
    oidc: false,
    provider: "github",
    ...codeFrom(githubJsonAuthorization),
    verifier: undefined,
  });
  // The code carries the challenge; the verifier is intentionally omitted, so
  // this request proves the error path is JSON even for GitHub.
  assert.equal(githubJsonToken.status, 400);
  assert.equal(githubJsonToken.json.error, "invalid_grant");
  ok("github-json-error");

  const discordVerifier = verifier();
  const discordAuthorization = authorize(main, {
    oidc: false,
    provider: "discord",
    verifier: discordVerifier,
    state: "discord-state",
  });
  const discordCode = codeFrom(discordAuthorization).code;
  const discordToken = await exchange(main, {
    oidc: false,
    provider: "discord",
    code: discordCode,
    verifier: discordVerifier,
  });
  assert.equal(discordToken.status, 200, discordToken.body);
  assert.match(discordToken.headers.get("content-type") ?? "", /application\/json/);
  const discordProfile = await userinfo(main, {
    oidc: false,
    access: discordToken.json.access_token,
  });
  assert.equal(discordProfile.status, 200);
  assert.equal(discordProfile.json.id, "1");
  assert.equal(discordProfile.json.username, "useroauth");
  assert.equal(discordProfile.json.verified, true);
  ok("discord-json-token-and-profile");

  const gitlabVerifier = verifier();
  const gitlabAuthorization = authorize(main, {
    oidc: false,
    provider: "gitlab",
    verifier: gitlabVerifier,
    state: "gitlab-state",
  });
  const gitlabToken = await exchange(main, {
    oidc: false,
    provider: "gitlab",
    code: codeFrom(gitlabAuthorization).code,
    verifier: gitlabVerifier,
  });
  assert.equal(gitlabToken.status, 200, gitlabToken.body);
  assert.match(gitlabToken.headers.get("content-type") ?? "", /application\/json/);
  const gitlabProfile = await userinfo(main, { oidc: false, access: gitlabToken.json.access_token });
  assert.equal(gitlabProfile.status, 200);
  assert.equal(gitlabProfile.json.sub, "1");
  assert.equal(gitlabProfile.json.name, "User Name");
  assert.equal(gitlabProfile.json.email, "useroauth@localhost.test");
  ok("gitlab-json-token-and-profile");

  const githubJsonVerifier = verifier();
  const githubJsonAuthorizationOk = authorize(main, {
    oidc: false,
    provider: "github",
    verifier: githubJsonVerifier,
    state: "github-json-ok-state",
  });
  const githubJsonCode = codeFrom(githubJsonAuthorizationOk).code;
  const githubJsonOk = await call(main, `${prefix}/token`, {
    method: "POST",
    headers: {
      "content-type": "application/x-www-form-urlencoded",
      accept: "application/json",
    },
    body: query({
      grant_type: "authorization_code",
      client_id: "mock",
      client_secret: "123456",
      redirect_uri: callback,
      code: githubJsonCode,
      code_verifier: githubJsonVerifier,
      provider: "github",
    }),
  });
  assert.equal(githubJsonOk.status, 200, githubJsonOk.body);
  assert.match(githubJsonOk.headers.get("content-type") ?? "", /application\/json/);
  assert.ok(githubJsonOk.json.access_token);
  assert.equal(githubJsonOk.json.id_token, undefined);
  ok("github-json-negotiation");

  const appleAuthorization = await call(
    main,
    `${prefix}/authorize?${query({
      response_type: "code",
      client_id: "mock",
      redirect_uri: callback,
      provider: "apple",
      state: "apple-state",
      scope: "name email",
    })}`,
  );
  assert.equal(appleAuthorization.status, 200);
  assert.match(appleAuthorization.headers.get("content-type") ?? "", /text\/html/);
  assert.match(appleAuthorization.body, /method="post"/);
  assert.match(appleAuthorization.body, /name="code"/);
  assert.match(appleAuthorization.body, /name="state" value="apple-state"/);
  ok("apple-form-post");

  const googleVerifier = verifier();
  const googleAuthorization = authorize(main, {
    provider: "google",
    verifier: googleVerifier,
    state: "google-state",
    nonce: "google-nonce",
  });
  const googleToken = await exchange(main, {
    provider: "google",
    code: codeFrom(googleAuthorization).code,
    verifier: googleVerifier,
  });
  assert.equal(googleToken.status, 200, googleToken.body);
  assert.ok(googleToken.json.id_token);
  verifyIdToken(googleToken.json.id_token, publicKey, {
    issuer: "https://accounts.google.com",
    audience: "mock",
    nonce: "google-nonce",
  });
  assert.equal(googleToken.json.id_token.split(".").length, 3);
  ok("google-id-token");

  const microsoftVerifier = verifier();
  const microsoftAuthorization = authorize(main, {
    provider: "microsoft",
    verifier: microsoftVerifier,
    state: "microsoft-state",
    extra: { tenant: "contoso" },
  });
  const microsoftToken = await exchange(main, {
    provider: "microsoft",
    code: codeFrom(microsoftAuthorization).code,
    verifier: microsoftVerifier,
    extra: { tenant: "contoso" },
  });
  assert.equal(microsoftToken.status, 200, microsoftToken.body);
  const microsoftTokenDecoded = verifyIdToken(microsoftToken.json.id_token, publicKey, {
    issuer: "https://login.microsoftonline.com/contoso/v2.0",
    audience: "mock",
  });
  assert.equal(microsoftTokenDecoded.claims.tid, "contoso");
  ok("microsoft-tenant-id-token");

  // -------------------------------------------------------------------------
  // Production gate
  // -------------------------------------------------------------------------
  const denied = await call(production, `${prefix}/.well-known/openid-configuration`);
  assert.equal(denied.status, 404);
  const deniedLegacy = await call(production, prefix);
  assert.equal(deniedLegacy.status, 404);
  ok("development-only-gate");

  console.log(`oauth2-mock-proof: ${passed.length} scenarios passed`);
} finally {
  await main.dispose();
  await production.dispose();
}