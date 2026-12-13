# Журнал разработки AMRI VPN

Каноническая техническая память проекта. Перед продолжением из нового чата читать этот файл и корневой `AGENTS.md`, затем проверять свежий `main`, открытые PR и CI. Здесь записываются проверяемые инженерные решения, причины, результаты тестов, текущее состояние и следующие шаги. Скрытый chain-of-thought, credentials, raw URI, subscription URL, browsing history и персональные идентификаторы сюда не записываются.

## Архитектурные инварианты

- Общая логика AMRI — Rust workspace; Windows UI — eframe/egui; Android — `VpnService` + Kotlin + Rust JNI.
- AMRI выбирает маршрут; transport/core только исполняет. Внешний VPN-core не владеет scoring/learning/UI.
- UI показывает ON/`Protected` только после подтверждения transport + packet forwarding + DNS + leak/default-route capture + public egress одного generation.
- Credentials запрещены в process args, Debug, telemetry и plaintext temp files.
- Windows secrets — DPAPI; Android secrets — Android Keystore/AES-GCM.
- Multi-secret credentials имеют typed shape. Make-before-break обязателен; аварийный failover не должен блокироваться hysteresis.
- Android current `Network` остаётся ephemeral и не логируется/не сохраняется.
- Adaptive MTU реагирует только на классифицированный PMTU/fragmentation evidence, не на generic packet loss.
- Android active TUN routing не равен Android OS lockdown. Windows protected lifecycle дополнительно удерживает fail-closed WFP-фильтры на время активной generation; это не постоянная системная политика вне жизненного цикла AMRI.
- Canonical artwork — `assets/brand`, byte integrity — `asset-blobs.lock`. Core-ветки не заменяют утверждённые изображения.
- Developer visual tools не включаются в Windows Setup/Android APK.

## Реализовано до текущего этапа

### Route intelligence / runtime

- Multi-subscription pool с dedup fingerprint.
- RouteScore: latency, jitter, loss, DNS, TCP/TLS, throughput, historical success, stability, traffic class.
- Confidence + hysteresis, circuit breaker/cooldown/backoff, quality-bounded hot pool, короткая parallel micro-race.
- `amri-runtime` связывает probes/race → health/quarantine → hot pool → stable decision.
- Shadow Race использует quorum/confidence без искусственного countdown.

Причина: массовые races расходуют трафик/батарею и вызывают flapping; route selection должен оставаться независимым от VPN-core.

### Typed transport / secrets

- `TransportManager`: route slots, make-before-break replacement, rollback.
- Session подтверждает route/adapter/node fingerprint реально запущенного transport.
- External core получает credential config через zeroizing memory/stdin.
- Transport-ready означает process + loopback inbound readiness.
- Production typed materialization/rendering: VLESS, Trojan, Shadowsocks, Hysteria2, TUIC, VMess TCP.
- WireGuard и VMess WS/gRPC пока не считаются production-supported и должны fail-closed.
- Route Proof создаёт pseudonymous HMAC-linked evidence только после transport-confirmed transition.
- Windows imported nodes сохраняются через DPAPI; Android secure store использует Keystore-backed AES-256-GCM.

### Windows Protected lifecycle — merged PR #31

Merge main: `11cc3f7f02ba273c9b8a8d91eca29e94c20c3871`.
Final PR CI #222: Windows fmt/theme/test/check + Android JVM/NDK/APK ABI/assets green.

Реальный путь:

`Windows apps → Wintun → tun2proxy → local SOCKS → selected VPN server`

Сделано:

- official Wintun 0.14.1 prerequisite + Administrator preflight;
- все A/AAAA VPN-сервера разрешаются до default-route takeover;
- `/32`/`/128` bypass предотвращает routing loop transport через собственный TUN;
- `tun2proxy 0.8.3`, IPv4/IPv6, DNS `OverTcp`, bounded MTU/MSS;
- route/DNS setup+restore через `tproxy-config 7.0.7`;
- public egress + fixed DNS readiness;
- `TransportUiState::Ready` означает полный Protected, а не только local SOCKS;
- 1-second watchdog: потеря forwarding снимает protected generation и останавливает transport fail-closed;
- normal teardown: system forwarding/routes/DNS first, encrypted transport second;
- Windows ON artwork только после полного readiness gate.

После этого в `main` слит dynamic-session WFP Kill Switch (`3f1b8d3`). Он fail-closed блокирует обход активного защищённого маршрута, но намеренно снимается при корректном завершении AMRI и не выдаётся за Android OS lockdown или постоянную корпоративную политику Windows.

### Android forwarding/readiness — merged #24/#25

- `amri-android-ffi` cross-build arm64-v8a + x86_64 через pinned `cargo-ndk 4.1.2`.
- Android `VpnService` public IPv4/IPv6 TUN + DNS.
- `tun2proxy 0.8.3` TUN → local SOCKS, DNS `OverTcp`, IPv6, MSS=MTU-40.
- Shared Rust protection gate OFF/PREPARING/PROTECTED.
- Adaptive MTU JNI state.
- Public forwarding только после ready local transport.
- Forwarding watchdog снимает PROTECTED при потере generation.
- Always-on/lockdown определяется отдельно и не подменяется обычным TUN claim.

## Активный этап: Android production transport owner — PR #32

Branch: `work/android-production-transport`.

### Transport owner

Добавлен Rust-owned supervised transport lifecycle:

- `crates/amri-android-ffi/src/transport_owner.rs`;
- raw URI сразу помещается в `Zeroizing`;
- `parse_node_uri` → `materialize_connect_request` → typed credentials;
- `SupervisedProcessAdapter` + `SingBoxRenderer`;
- credential-bearing config идёт в sing-box через stdin;
- process args и logs credentials не содержат;
- JNI/Kotlin boundary имеет только start/stop/state и строгие status codes.

### Android self-VPN loop protection

Public TUN вызывает `addDisallowedApplication(service.packageName)`.

Почему: bundled sing-box запускается как AMRI subprocess того же app UID. Если не исключить AMRI package из собственного VPN, upstream transport может попасть обратно в TUN, который сам же обслуживает, и образовать routing loop.

Trade-off: direct sockets самого AMRI теперь обходят TUN, поэтому старый direct TCP probe больше не может доказывать VPN egress.

Решение: public egress проверяется через настоящий SOCKS5 CONNECT к ready local transport (фиксированные numeric endpoints), а состояние TUN/tun2proxy проверяется отдельным signal. Только оба слоя вместе могут дать PROTECTED.

### Bundled Android transport

Pinned official sing-box `1.14.1`:

- Android arm64 archive SHA-256: `34e2373cfcdd17ef3a0cac13d7f9f971e206257413a9f7b1da63ea02bcf88aab`;
- Android amd64 archive SHA-256: `43d1b49a3086ad12092f028cbe3efb28422c2a6114d0dfb0ea18d0c2427573dc`;
- Windows amd64 archive SHA-256: `5197f16d492d93202dc623622149a6ed040f8eca263128f91d603f2b901baa89`.

CI/release download official archives, verify exact SHA-256, then stage Android executables as extracted ABI runtime `libsing_box.so` under `arm64-v8a` and `x86_64`. Android runtime launches it from `applicationInfo.nativeLibraryDir`.

`THIRD_PARTY_NOTICES.md` records GPLv3+ source/license obligations and exact pins.

### Android service lifecycle

`AmriVpnService` now:

1. initializes native runtime and network observation;
2. creates control-only TUN;
3. enters SERVICE_READY;
4. on background transport executor loads the selected encrypted node;
5. starts bundled transport and requires RUNNING;
6. activates public forwarding;
7. enters PROTECTED only after complete readiness;
8. watchdog requires both transport RUNNING and forwarding protected readiness.

Stop/failure uses generation cancellation and reverse ownership teardown. Raw node URI is not carried in service Intent.

### Encrypted Android node pool + real selector

`AndroidNodeStore.kt` stores the credential-bearing URI list as encrypted JSON in `AndroidKeystoreSecretStore`, slot `android-node-pool:v1`.

- ordinary UI prefs store only selected index;
- raw URI is not logged or placed in Intent/process args;
- import supports production materialized schemes;
- UI shows safe protocol/name/fingerprint only;
- users can import multiple node links, select a real node and delete a selected node;
- node-management UI is localized EN/RU/ES/PT/FR/DE/ZH-CN/HI/AR.

### Android verification evidence

CI #242, run `35053060341`, head `8ef1fec0f3b8e5150dda19c8ea8e22d9d20ec179` was fully green:

- Windows fmt/theme/workspace tests/check — success;
- Android canonical assets — success;
- official Android sing-box SHA checks — success;
- Rust NDK build arm64-v8a + x86_64 — success;
- JVM tests + APK assemble — success;
- APK contains Rust JNI for both ABIs — success;
- APK contains bundled sing-box runtime for both ABIs — success.

После этого добавлены 9-language node-management resources, resource wiring, manifest warning cleanup и developer visual guide. Финальный current-head CI всё равно обязателен перед merge.

## Developer-only visual editing

Canonical editable source:

`design/amri-ui-theme.json`

Local source tool:

`tools/amri-ui-studio/index.html`

Guide:

`docs/VISUAL_EDITING_GUIDE_RU.md`

UI Studio позволяет визуально менять colors/radii/sizes/spacing и переключать phone/Windows preview. Square→circle делается радиусом около половины размера control. JSON экспорт затем генерирует platform constants через `scripts/generate_ui_theme.py`.

Инструмент не включается в пользовательские artifacts. Для полностью свободного drag/drop макета подходят Penpot/Figma; runtime остаётся responsive, чтобы не ломать разные экраны, длинные переводы и арабский RTL.

Если исходный GitHub repository публичный, source/editor технически видим другим людям. Буквально owner-only source access требует private repository или отдельного private development repository. Это отдельное решение владельца; приложение само developer editor не содержит.

## Installers / release packaging

`.github/workflows/installers.yml` собирает:

- `AMRI-VPN-Windows-Setup.exe`;
- `AMRI-VPN-Android.apk`.

Windows package:

- official sing-box 1.14.1 exact hash;
- official signed Wintun 0.14.1 archive SHA-256 `07c256185d6ee3652e09fa55c0b673e2624b565e02c4b9091c79ca7d2f24ef51`;
- NSIS setup requests elevation and installs runtime beside app.

Android package:

- Rust JNI arm64-v8a + x86_64;
- official pinned sing-box arm64/amd64;
- current CI artifact is debug-signed unless a private production keystore is supplied outside git.

PR #32 merged as `bfc09d9322a0997186e0f33f7fd84d9b7fc35d6a`.

Post-merge verification:

- CI run `35053692063`: Windows fmt/tests/check and Android tests/NDK/APK — success;
- installer run `35053691970`: Windows NSIS and Android APK — success;
- Windows Setup SHA-256: `765ef1977193222d18681f42346603b3c5bce54d9fa75be32e0dc19bbd17f671`;
- Android APK SHA-256: `f990694abef0b5967490fe1c0ae9e09cdc2f5be9910ec9cc35235b6ea2774344`;
- APK inspection confirmed Rust JNI and pinned sing-box for arm64-v8a and x86_64;
- Windows job verified pinned sing-box/Wintun archives and NSIS packaged 105,047,719 bytes of install data.

The exact-power PNG import workflow from parallel work did not install replacement artwork: uploaded base64 parts do not contain the start of an XZ stream, so padding cannot repair them. Existing approved SVG buttons remain active and byte-locked. Exact replacement PNGs must be re-uploaded from their original files; do not synthesize or silently substitute them.

## Responsive release UI stage

What changed:

- Windows layout now switches from the full sidebar to a compact header/navigation below 920 logical pixels and allows a 560×520 minimum window instead of forcing 980×680.
- Windows cards stack status/actions when the content column is narrow, while ultra-wide screens cap the readable content column at 1120 logical pixels.
- Android derives spacing and control sizes from screen width, height and font scale; optional header artwork/subtitle disappear before essential actions can clip.
- Android enforces at least 48 dp icon touch targets, uses a smaller hero in short landscape, equal-width mode controls and a centered 720 dp maximum column on tablets.
- Pure layout policies cover minimum/split-screen Windows, 320 dp phones, large text, short landscape and large tablets.

Why: the previous fixed 600 px Windows content floor plus permanent 236 px sidebar overflowed narrow windows; the Android header always reserved 56 dp artwork and two fixed controls, which could collide on narrow screens or with accessibility font scaling.

Trade-off: compact layouts intentionally hide only the decorative Android subtitle/logo and move Windows navigation into a wrapped top row. All connection, routing, language and settings actions remain reachable.

Verification at the local stage: canonical visual bytes/theme generation pass; standalone Windows responsive-policy tests pass 4/4. Full Windows target and Android Gradle verification remains mandatory in CI because the local Linux environment is not the release platform.

PR #59 (`work/final-responsive-release`, code head `35f3243092c05534f5e99898b179d069af070d02`) completed the required remote verification on 2026-09-29:

- CI run `36536872942`: Windows fmt/theme/tests/check/release build/diagnostic/smoke and Android JVM/NDK/APK — success;
- installer run `36536872869`: Windows portable/NSIS install-launch-autostart-uninstall verification, Android APK and developer visual source — success;
- tray run `36536872911`: resident tray lifecycle and single-instance handoff — success;
- Android signing run `36536872891`: release APK build and signature verification — success;
- release-candidate run `36536872914`: Windows and Android packages plus visual source — success; publish job was intentionally skipped for the pull-request event.

Remote compare confirmed one commit ahead of `main`, zero commits behind, with exactly the eight reviewed responsive-stage files. PR #59 was reported mergeable and clean after all 11 check-runs completed (10 success, one expected publish skip).

## CURRENT STATE

- Canonical `main`: `3f3b0ab0aa3aa7b3366515ef3c4aabda2675c775`.
- Post-merge verification after Android network-recovery hardening (#60) and release-compliance hardening (#61) is fully green:
  - CI `37420324341`;
  - installable packages `37420324348`;
  - Windows tray gate `37420324384`.
- Android stale default-network callbacks are rejected; offline start, network return during PREPARING/FAILED and Wi-Fi/mobile handoff recovery are covered by deterministic tests.
- Windows and Android dependency compliance is automated: locked Rust inventory, Android release runtime dependency graph, third-party notices inside Windows portable + Android APK, release artifacts and checksums.
- Windows end-to-end VPN path, Wintun forwarding, DNS/default-route capture, supervised recovery and active-generation WFP Kill Switch are implemented.
- Android production transport, encrypted node pool, Smart/Manual selection, VpnService/TUN forwarding and recovery are implemented.
- VMess/VLESS/Trojan/Shadowsocks/Hysteria2/TUIC rendering is production materialized; V2Ray TCP/WebSocket/gRPC/HTTP/HTTPUpgrade and typed TLS/Reality are supported fail-closed.
- Windows tray companion, optional autostart, NSIS/portable packaging and Android installable APK are built and smoke-tested by CI.
- Approved artwork remains unchanged and byte-locked; developer visual source is not shipped in user applications.

### Active stage: Windows production signing

Branch: `work/windows-production-signing`.

What changed:

- added `scripts/sign_windows_artifacts.ps1` with fail-closed thumbprint verification, SHA-256 Authenticode signing and post-sign verification;
- PFX password is consumed through secure certificate import and is not passed to `signtool` process arguments;
- PR release-candidate jobs create a short-lived self-signed code-signing certificate and exercise the complete Windows signing path without owner secrets;
- non-PR release runs require `AMRI_WINDOWS_PFX_BASE64`, `AMRI_WINDOWS_PFX_PASSWORD` and `AMRI_WINDOWS_CERT_THUMBPRINT`;
- production Windows app + launcher are signed before portable ZIP creation; NSIS setup is signed after build; production releases use RFC3161 timestamping;
- `docs/RELEASE_SIGNING.md` records owner secret names, boundaries and release rules.

Why: Windows public distribution must not depend on an unsigned installer/binary path, and the release gate must fail closed if owner signing material is missing or does not match the configured certificate identity.

Trade-off: baseline signing uses a provider-neutral owner PFX in GitHub Secrets instead of coupling AMRI to Azure Key Vault/HSM. A hardware/cloud signing backend can later replace certificate materialization without changing application code or release artifact boundaries.

Verification: PR exact-head Windows signing path and full release CI are required before merge. Owner/public-trust signing itself cannot be truthfully proven until the owner supplies the real certificate secrets; PR CI uses an intentionally ephemeral trusted test certificate only to validate the machinery.

### 2026-10-11: release gate recovery and verification limits

What changed: fixed two literal `\\n` sequences in `.github/workflows/release.yml` that made PowerShell parse `-Append\\n` as a parameter in both PR and owner-certificate paths. Commit `55ee146911388bd79fa63df19f2ddbcfcb2bbaa8` is on the existing PR #62 branch.
 A follow-up static audit found `scripts/sign_windows_artifacts.ps1` had a truncated `Find-SignTool` expression and a duplicated implementation block. Commit `9660988cc918c38978d7cb16eeb4ec44dd232960` restores one complete signing path and removes only certificates newly imported by this run. Windows UI commit `96a523f12f2f5eb2fd1c7cff5fd82eeeee80c4eb` removes duplicate Smart toggles from Home and Settings, leaving one Smart/Manual selector on Home. Mode changes are disabled while connecting or protected so the visible choice cannot disagree with the active tunnel.
Why: release-candidate run `37432109196` passed Windows tests and release compilation but failed while creating the ephemeral PR signing certificate, before signature, portable, and installer checks. The log reports `A parameter cannot be found that matches parameter name 'Append\\n'`.

Trade-off: signing checks and fail-closed production secret requirements remain intact. Windows mode selection now happens in one place; the user disconnects before choosing another mode.

Verification: the repaired PowerShell helper parses with zero errors in PowerShell 7. New exact-head CI, packaging, tray, Android signing, and release-candidate runs are required for the final branch head; final outcomes must be recorded after completion. Previous ordinary CI, installable packages, tray, and Android signing at `4b8aec8` succeeded; the release-candidate Windows job failed as above. The available local Windows workspace has no Rust/Gradle/ADB installation or accessible network-adapter inspection, and no owner test node/device was provided. Physical public-egress, DNS leak, Wi-Fi/mobile handoff, and sleep/resume remain unverified.

Follow-up CI evidence: release-candidate run `38161051071` reached Windows Authenticode signing. `signtool sign` succeeded, but `Get-AuthenticodeSignature` returned `UnknownError` for the deliberately self-signed PR certificate. Commit `a88694e42c53217bfd56932ddbe8dda5c2cdc743` allows this trust status only in the PR test-certificate path after checking the embedded signer thumbprint; production still requires `signtool verify /pa` and `Valid`. This does not establish public trust or physical VPN readiness. Final-head release-candidate verification remains required.

Current state: PR #62 remains open. No GitHub release exists. Windows/Android UI and forwarding/recovery behavior reported by prior CI are implementation claims, not physical VPN proof.

Next priorities: (1) finish exact-head release-candidate signing/installer verification and fix any new failure; (2) review/merge PR #62 only after green gates; (3) run owner-node physical Windows/Android VPN tests; (4) provide owner signing material and publish a release candidate after those checks.

Known risk: an OS VPN indicator alone does not prove packet forwarding or public egress. Keep PROTECTED gated on the full readiness chain.

### 2026-10-11: verified release-candidate code head

Code head `a88694e42c53217bfd56932ddbe8dda5c2cdc743` completed the Windows release-candidate job after the scoped self-signed certificate fix. Final journal head `30f97cceb29cd95821d902383c295c67c6de516a` completed:

- CI `38161752371` — success (Windows and Android);
- installable packages `38161752392` — success (Windows installer/portable, Android APK, visual source);
- Windows tray `38161752356` — success;
- Android signing `38161752369` — success with PR certificate;
- release-candidate `38161752372` — success: Windows signed binaries, portable ZIP and NSIS installer; Android APK, compliance inventory and visual source. Publish job skipped as expected for a PR.

Why/verification boundary: CI proves build, tests, artifact composition and temporary-certificate signing machinery. It does not prove a physical VPN tunnel, Wi-Fi/mobile handoff, public-trust Windows signature or owner-signed Android APK. The available Windows installation predates this branch; no connected Android device is available. The owner supplied a test subscription in chat; its URL and credentials must not be copied into this journal, CI or logs. Local system network-adapter inspection was denied, and no current-head application has been run here with Administrator permissions.

Current state: PR #62 is open and mergeable, no GitHub release has been published. Next: owner-device Windows/Android egress, DNS/IP leak, handoff and sleep/resume checks; configure production signing secrets; then merge and publish a verified prerelease.


## Remaining release/hardening work

1. Real-device E2E on Windows and Android with owner-provided test nodes and physical hardware: real public egress, DNS/IP leak, Wi-Fi/mobile handoff and sleep/resume.
2. Owner production signing material:
   - Android owner release keystore + expected SHA-256 certificate fingerprint;
   - Windows public-trust code-signing PFX + expected certificate thumbprint.
   The release workflows fail closed without these secrets.
3. WireGuard single-peer URL support is under test. Native wg-quick files and split routes remain unsupported.
4. PMTU telemetry should eventually feed classified evidence from the actual forwarding/transport path; generic packet loss remains forbidden.
5. Exact replacement power PNGs remain optional owner artwork work, not a runtime/release blocker; approved byte-locked SVG controls remain canonical.

## Постоянный протокол разработки

- Перед крупным этапом: fresh `main` + PR/branch compare.
- При параллельной работе: сохранить чужие изменения, не force-overwrite.
- После этапа: WHAT / WHY / trade-offs / verification / current state / next / known issues.
- Не писать скрытый chain-of-thought; только проверяемые инженерные решения.
- Не утверждать релизную готовность до зелёного CI и фактической сборки artifacts.

### Subscription import on the Windows and Android entry paths

Windows pasted provider payloads now reuse the existing base64 decoder. The Rust parser checks the 8 MiB limit before parsing direct lines or allocating a compact copy. Android bounds pasted input by character count and performs fetching and decoding off the main thread. The activity merges successful results with the current pool on the UI thread so concurrent imports and deletions are respected. Failed fetches preserve stored nodes. Storage formats are unchanged. The Rust base64 regression now invokes the same import function as the Windows UI. Local verification: git diff --check and python3 scripts/verify_visual_assets.py passed. Device import, offline recovery and packet forwarding still require platform verification.

Route recovery: Rust scoring requires at least one successful probe in the current sample set. Historical reliability alone could previously select an unreachable node. The hot pool enforces positive scores even with relaxed policy floors. Added regression coverage for a fully failed sample window.

Windows leak protection: WFP and bypass routes now receive only the IP actually pinned in the transport configuration. A DNS answer with several addresses no longer opens direct routes to unused addresses. The hostname pinning test covers multiple answers and retained TLS SNI. Physical WFP enforcement still needs an elevated Windows session.

### Test package identity and transport recovery

The PR candidate build now produces the signed Android App Bundle alongside the APK, checks both native ABI payloads, and distributes the final Windows setup/portable and Android packages together with version and individual SHA-256 sums. Production signing and publishing remain separately gated. The loopback transport test imports a Shadowsocks node through the Rust materializer, supervises the packaged core and checks delivery with a local encrypted peer present, absent and restored. This isolates the proxy path from OS route, DNS and kill-switch tests. Linux cloud compiled the test but its kernel denied the core's netlink socket; Candidate CI runs the network test on a hosted runner. Review physical handoff and OS leak behavior separately.

WireGuard candidate: the shared materializer validates one peer, base64 keys, tunnel addresses and optional preshared key; the production renderer creates a userspace sing-box endpoint. Full tunnel only; unsupported options and duplicate fields fail closed. Android uses the shared materializer through JNI. The loopback integration test requires a successful HTTP response from a controlled peer, followed by failure when it is stopped. OS tunnel and device validation are separate.
