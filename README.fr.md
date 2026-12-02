<div align="center">

<img src="public/icons/icon-192.png" width="96" height="96" alt="RUNIX"/>

# RUNIX

**BUILD. TEST. SHIP.** The Rust-native delivery engine.

[English](README.md) · **Français** · [Español](README.es.md)

[Site sur Heroku](https://runix-06dd8c1944df.herokuapp.com/) · [Site sur GitHub Pages](https://maxlestage.github.io/RUNIX/)

</div>

---

RUNIX est une plateforme CI/CD complète, 100 % Rust, conçue pour automatiser tout le
cycle de vie d'un logiciel : du commit à la compilation, aux tests, à la sécurité, aux
artefacts et au déploiement. Une alternative indépendante à GitHub Actions et GitLab CI,
avec une architecture distribuée, des runners autonomes et une interface professionnelle.

Le projet est en développement (phase 01 sur 12). Ce dépôt contient **la plateforme**,
une crate par composant, et **son site de présentation** : ce qu'est RUNIX, ses vingt-neuf modules, son laboratoire de simulation, son architecture et sa feuille
de route.

## La plateforme

RUNIX se construit phase par phase, en suivant [sa feuille de route](https://maxlestage.github.io/RUNIX/fr/roadmap/).
Ce qui existe aujourd'hui :

| Crate | Rôle |
|---|---|
| [`crates/runix-workflow`](crates/runix-workflow) | le format des workflows (YAML), ses contrôles (jobs inconnus, cycles, matrices, ressources, retries, conditions `if:`), et son plan : chaque job, matrices développées, en étapes d'un DAG |
| [`crates/runix-executor`](crates/runix-executor) | exécute un pipeline sur cette machine : un job démarre dès que ses dépendances sont passées, plusieurs à la fois, chaque tentative dans un nouveau répertoire de travail (`checkout` y copie le projet) ; logs, codes de sortie, timeouts, retries, approbations, artefacts avec leur SHA-256. Les jobs simulés ne sont jamais exécutés, et un job qui exige un autre système d'exploitation est signalé indisponible. Un job avec `container: <image>` tourne dans un nouveau conteneur Docker, détruit ensuite, et ses ressources sont appliquées par Docker (CPU, mémoire sans swap supplémentaire, processus, réseau coupé) |
| [`crates/runix-runner-agent`](crates/runix-runner-agent) | l'agent d'une machine : ce qu'elle est (OS, architecture, CPU, mémoire, disque libre) et ce qu'elle sait exécuter (Git, Docker, Cargo, Node, Python, Go, Java, Swift, SwiftPM ; sur un Mac : Xcode, SDK iOS, simulateurs, XCTest, XCUITest, archives, export IPA, notarisation), détecté en lançant les outils. Il n'ouvre jamais un trousseau de lui-même : la signature reste « non vérifiée ». La CI le vérifie sur un vrai Mac avec Xcode |
| [`crates/runix-scheduler`](crates/runix-scheduler) | place chaque job sur une machine capable de l'exécuter (système, architecture, pool, Docker pour un conteneur), la moins chargée ; un job attend quand toutes les machines compatibles sont occupées, et quand aucune ne convient, il dit pourquoi, machine par machine. `runix pipeline run` vérifie chaque job face à ce qu'est réellement cette machine |
| [`crates/runix-runner`](crates/runix-runner) | le protocole entre un serveur et les agents (HTTP et JSON ; l'agent parle toujours le premier, donc une machine derrière un pare-feu n'a besoin d'aucun port ouvert) et la boucle de l'agent : il s'enregistre avec un jeton d'enregistrement, reçoit un secret qui lui est propre, demande les jobs que sa machine sait exécuter, clone la source au commit, les exécute pour de vrai, transmet leurs lignes et rend leurs résultats |
| [`crates/runix-api`](crates/runix-api) | le serveur RUNIX (Axum, Tokio) : on lui soumet des pipelines, le scheduler confie chaque job à l'agent le moins chargé capable de l'exécuter (un job pour Mac ne va jamais qu'à un Mac ; un job qu'aucune machine ne peut exécuter dit pourquoi), les jobs d'un agent qui ne répond plus retournent dans la file quand leur `retry: { on: [runner_lost] }` le permet. Les secrets des agents ne sont conservés qu'en SHA-256. Son interface web (connexion avec un jeton : cookie de session `HttpOnly`, `SameSite=Strict`) montre les pipelines, leurs jobs avec la raison de chaque attente, les logs et les agents ; rendue par le serveur, sans JavaScript, mobile d'abord, avec une Content Security Policy stricte, des pages qui se rechargent tant que quelque chose tourne. Avec `--database`, chaque changement est écrit dans PostgreSQL et rechargé quand le serveur redémarre : les agents gardent leurs identifiants, les jobs leur état et leurs logs |
| Git | `POST /api/v1/hooks/git` reçoit les webhooks de GitHub, Gitea et Forgejo, signés en HMAC-SHA256 (`runix server --webhook-secret`, ou `RUNIX_WEBHOOK_SECRET`) : pour un push, le serveur lit `.runix/pipeline.yml` au commit poussé, vérifie son `trigger:` (branches, tags, fichiers modifiés, en globs : `release/*`, `src/**`) et lance le pipeline à ce commit, ou répond pourquoi il ne le lance pas |
| [`crates/runix-artifacts`](crates/runix-artifacts) | les artefacts : un agent envoie les fichiers des artefacts d'un job réussi (seulement ceux que le serveur n'a pas), le serveur garde chaque contenu une seule fois sous son SHA-256 (dédupliqué, dans `runix server --data`), refuse un fichier dont le contenu ne correspond pas au SHA-256 annoncé, le revérifie à chaque téléchargement et ne sert jamais un fichier abîmé. Listés dans l'API et l'interface web, téléchargés avec un jeton ou une session |
| [`crates/runix-secrets`](crates/runix-secrets) | les secrets : chiffrés au repos sur le serveur (AES-256-GCM, un nonce aléatoire à chaque fois, le dépôt et le nom liés au chiffré ; la clé dans `RUNIX_SECRETS_KEY` ou un fichier du dossier de données lisible par son seul propriétaire), limités à un dépôt et à certaines de ses branches, donnés seulement aux jobs qui les nomment (`secrets: [DEPLOY_TOKEN]`), masqués en `***` dans les logs par l'exécuteur puis par le serveur, jamais sur une ligne de commande. `runix secret set` lit la valeur sur l'entrée standard ; `list` ne montre jamais de valeur ; `set` à nouveau fait la rotation, `delete` révoque. En local, `runix pipeline run` les prend dans l'environnement |
| Releases | `runix release create --pipeline ID --version 1.2.0` fait un brouillon à partir d'un pipeline réussi : ses notes (écrites à partir du pipeline, ou données), les checksums de ses fichiers (les artefacts du pipeline, `SHA256SUMS` comme l'écrit `sha256sum`) et sa provenance (dépôt, commit, branche, pipeline, chaque job avec son résultat, la machine et les outils qui l'ont exécuté, ses tests). `publish`, `unpublish` (jamais supprimée, son historique reste), `list`, `show` ; une page Releases dans l'interface web. Un pipeline échoué ne fait pas de release ; un pipeline hybride seulement une release simulée, jamais publiée. `runix release simulate` montre ce que serait une release, ici, et ne publie rien |
| Déploiements | les environnements (`runix env set production --deploy CMD --check CMD --strategy canary --instances 3 --approval --published-only --auto-rollback`) disent comment une release s'y déploie ; `runix deploy 1.2.0 --to production --wait` en fait un vrai pipeline au commit de la release, découpé par la stratégie (rolling : une instance après l'autre ; recreate : arrêt, puis toutes ; blue-green : la couleur inactive, puis la bascule ; canary : une instance, puis les autres), exécuté par les agents. Approbations, environnements verrouillés, un journal (`runix env show`), un retour arrière à la main (`runix env rollback`) ou tout seul quand un health check échoue, et ce qui change par rapport à la version d'avant. Une release simulée n'est jamais déployée |
| Environnements de preview | `runix env set preview --deploy CMD --preview-url 'https://pr-{number}.preview.example.org' --preview-destroy CMD --preview-expires 72h` : chaque pull request dont le pipeline réussit est déployée dans son propre environnement, à son commit de tête (ses commandes reçoivent le commit, `preview-pr-N` et l’adresse), la pull request reçoit son adresse dans un commentaire à part, remplacé au fil de l’eau, et la preview est détruite à la fermeture de la pull request ou à son expiration. Un fork n’est jamais déployé. `runix env previews` les liste. Testé avec un vrai agent et un vrai dépôt Git : déploiement, fork écarté, destruction à la fermeture et à l’expiration |
| Replay | `runix pipeline replay ID --wait` (ou le bouton d'un pipeline dans l'interface web) relance un pipeline passé au même commit avec le même plan (inputs, valeurs de matrice et conditions tels que déclarés alors), puis le compare à l'original job par job : même résultat, mêmes artefacts octet pour octet (par SHA-256), et quels outils ou quel système ont changé sur la machine (chaque job les enregistre). Code de sortie 0 s'il se reproduit, 1 sinon, avec chaque différence |
| [`crates/runix-simulator`](crates/runix-simulator) | RUNIX LAB, le simulateur de machines : `runix simulator run --server URL --profile mac-mini` (ou `mac-pro`, `arm`, ou un fichier de profil de machine tel qu'écrit dans le cahier des charges) rejoint un serveur comme machine simulée. Il ne prend que les jobs marqués `execution: simulated` (jamais un vrai, et un vrai job ne va jamais vers lui), joue leurs étapes avec des durées déterministes, écrit des logs dont chaque ligne dit `[simulated]`, et peut simuler des pannes et des codes de sortie, de façon reproductible (`--failure-rate`, `--seed`). Le serveur ne prend jamais une réussite de sa part pour une vraie : le pipeline est hybride. Sans machine simulée du bon type, un job simulé est marqué simulé sans être joué, et le dit. Sur un Mac simulé, le moteur de simulation Mac répond à la place des outils Apple : `swift build/test`, `xcodebuild` (build, test, archive, `-exportArchive`, `-showsdks`), `xcrun simctl`, `codesign`, `xcrun notarytool`, envois vers App Store Connect ; il vérifie leurs paramètres face à la machine simulée (ses SDK : iOS, macOS, watchOS, tvOS, visionOS ; ses appareils de simulateur), échoue avec les codes de sortie des vrais outils (64, 70…) et dit, ligne par ligne, que rien n'a été compilé, signé, notarisé ni envoyé |
| [`crates/runix-tests`](crates/runix-tests) | le moteur de tests : une étape `- tests: junit.xml` (un fichier, ou un dossier de rapports) lit le JUnit XML, la langue commune de cargo-nextest, pytest, jest, xcodebuild…, même quand une étape précédente a échoué ; chaque test est gardé avec le run (suite, nom, résultat, durée, raison de l'échec). `runix tests` donne le dernier run, les tests échoués et les plus lents, les tests **instables** (réussis puis échoués sur le même commit, sans rien de non commité) et les régressions de durée. Les agents envoient leurs tests au serveur, qui les garde (en base aussi) et fait de même à travers les pipelines, par branche, runner et plateforme : `GET /api/v1/tests`, `runix tests --server URL [--branch --runner --platform]`, la page Tests de l'interface web, et les tests de chaque job sur sa page |
| [`crates/runix-monorepo`](crates/runix-monorepo) | l'intelligence monorepo : les paquets d'un workspace Cargo ou npm et leurs dépendances, lus dans le dépôt (`runix affected --graph`) ; les paquets qu'un changement touche, directement ou par ce qui dépend d'eux (`runix affected --since REF`) ; un job avec `packages: [api]` ne tourne que si un changement touche l'un d'eux (`runix pipeline run --since REF`), et dit pourquoi sinon ; sur le serveur, un push reçu par webhook fait de même avec les fichiers du push (une nouvelle branche ou un push forcé lance tout). Conservatrice : un lockfile, un manifeste de workspace, la configuration de la CI, un fichier hors de tout paquet, ou ne pas savoir ce qui a changé : tous les jobs tournent |
| Benchmarks (RUNIX LAB) | `runix lab benchmark scheduler\|queue\|pipeline\|api\|machine` met RUNIX sous charge avec le vrai code : le scheduler lui-même, ou un vrai serveur lancé dans le processus, piloté par de vrais agents à travers son API (par défaut 1000 pipelines, 10000 jobs, 1000 machines simulées). Le rapport : nombre, durée, débit, latences médiane, p95 et p99, mémoire maximale et CPU, échecs, saturation, et la comparaison avec le rapport précédent, gardé dans `.runix/benchmarks/`. En release sur un seul ordinateur : 10000 jobs de 1000 pipelines à travers l'API en 8 s environ, sans échec |
| Pannes (RUNIX LAB) | sur un serveur lancé avec `--lab` seulement, `runix lab fault` injecte des pannes aux effets réels, chacune une commande à scripter et rejouer : `machine offline NOM` (l'agent n'est plus entendu : plus de job, compté perdu, ses jobs retournent en file ou échouent), `machine unhealthy NOM` (plus de nouveau job), `network latency --ms 500` (chaque réponse en retard), `job timeout --job NOM`, `job fail --job NOM --code 42` (le job dépasse vraiment son temps ou échoue), `storage disk-full` (nouveaux artefacts refusés) ; `--duration 30s` pour qu'elle cesse seule, `list`, `clear` |
| Observabilité | `GET /metrics` au format texte de Prometheus (avec un jeton) : requêtes HTTP par route, méthode et statut avec un histogramme de leurs durées, agents en ligne/hors ligne et réels/simulés avec leurs jobs en cours et leur capacité, jobs par état, pipelines par résultat, placements du scheduler et temps d'attente des jobs dans la file (un histogramme), envois d'artefacts par résultat, déploiements, pannes du lab. `GET /api/v1/health` vérifie réellement chaque service : PostgreSQL répond à une requête, le stockage d'artefacts écrit un fichier et le relit, la clé des secrets s'ouvre, les agents en ligne (503 quand un service est tombé). `GET /api/v1/alerts` : des règles intégrées (un service tombé, des jobs qui attendent sans agent en ligne, des jobs qu'aucune machine en ligne ne peut lancer, la plupart des derniers pipelines en échec, des pannes en cours). `runix status --server URL` les affiche et échoue quand un service est tombé ou qu'une alerte est critique. Avec `--otlp-endpoint` (ou `OTEL_EXPORTER_OTLP_ENDPOINT`), chaque pipeline terminé part vers un collecteur OpenTelemetry en OTLP/HTTP sous forme de trace : le pipeline en span racine, chaque job en span enfant de sa mise en file à sa fin, avec son résultat, son agent, ses tentatives et son attente ; testé contre le collecteur officiel, dans Docker |
| Reprise | un serveur qui s'arrête et revient sur sa base ne perd rien des jobs en cours : l'agent continue de les exécuter, garde leurs lignes et leurs résultats tant que le serveur ne répond pas (ou qu'un proxy répond 502–504), et les livre à son retour ; les lignes sont numérotées par tentative et un résultat nomme sa tentative, si bien qu'un lot ou un résultat renvoyé (sa réponse perdue) n'est reçu qu'une fois, et le rapport d'une autre tentative est refusé. Testé avec PostgreSQL : le serveur arrêté 4 s au milieu d'un job, le job se termine entre-temps, ses 20 lignes, son artefact et son résultat arrivent une seule fois, à sa première tentative |
| Suspension, reprise, annulation | `runix pipeline pause/resume/cancel ID --server URL` (et `--job NOM` pour annuler un seul job) : un pipeline suspendu ne distribue aucun de ses jobs jusqu'à sa reprise ; un pipeline annulé termine comme annulé ce qui n'avait pas fini, et un job en cours est arrêté sur sa machine, son groupe de processus tué, en une seconde environ (l'agent l'apprend par son battement de cœur) ; ce qui dépend d'un job annulé ne s'exécute pas, et un pipeline annulé ne donne pas de release. Testé avec un vrai agent : un `sleep 30` arrêté en moins de 5 s, la machine libre pour le pipeline suivant |
| Multi-nœuds | `runix server --database URL --node NOM` lance un nœud d'un cluster sur un même PostgreSQL : le nœud qui détient un verrou consultatif de la base dirige et sert, les autres attendent (503, en disant quel nœud dirige) et tentent de prendre le verrou toutes les demi-secondes. Quand le leader meurt, PostgreSQL libère son verrou, un nœud en attente le prend, charge l'état depuis la base et sert ; un leader dont la connexion du verrou ne répond plus cesse de servir. `GET /api/v1/nodes`, servi par n'importe quel nœud : les nœuds, leur rôle, leur adresse (`--advertise`). Les agents reçoivent tous les nœuds (`--server URL,URL…`) et vont vers celui qui répond, en lui livrant ce qui attendait. Les nœuds partagent leur dossier `--data` (artefacts, clé des secrets). Testé sur un ordinateur : deux nœuds, le leader tué au milieu d'un job, le nœud en attente dirige en quelques secondes, le job se termine à sa première tentative, ses lignes une seule fois, son artefact téléchargeable depuis le nouveau leader. Actif/passif : un seul nœud sert à la fois |
| Sauvegardes | `runix backup --database URL --data DOSSIER --output DOSSIER` écrit chaque table de la base, ligne par ligne en JSON, en un seul instantané (le serveur peut continuer de tourner), avec ses migrations, et les fichiers du serveur (artefacts, clés des secrets et des releases) ; `runix restore` les remet dans une base vide, au schéma de cette version (une sauvegarde plus ancienne se restaure dans un RUNIX plus récent), et un dossier sans autres clés. Générique : une table ajoutée par une migration est sauvegardée telle quelle. Testé avec deux bases PostgreSQL : après restauration, le même pipeline, log, artefact, secret, release signée et journal d'audit, et le serveur numérote le pipeline suivant après eux |
| Diagnostic | `runix doctor` (nommé dans le cahier des charges) dit ce qui va et ce qui ne va pas, sans rien modifier : cette machine (système, CPU, mémoire, disque libre là où tournent les jobs, Git, Docker, les outils qu'un agent annoncerait), le workflow du projet, un serveur (`--server` : réponse et rapidité, horloge comparée, jeton, version comparée à celle de la commande, chaque service) et une base (`--database` : PostgreSQL et les migrations de RUNIX, sans en appliquer). Code de sortie 1 sur un problème, `--json`. Testé avec le binaire : bon et mauvais jeton, serveur qui ne répond pas, workflow qui ne tient pas, PostgreSQL vierge puis migré |
| Durcissement | chaque adresse cliente a un budget de requêtes (`--rate-limit`, 200 par seconde par défaut, le double d'un coup) : au-delà, 429 avec `Retry-After`, que les agents respectent ; une adresse dont les authentifications échouent 20 fois en une minute (`--auth-failures`) reçoit 429 jusqu'à la fin de la minute, si bien que jetons et secrets d'agents ne se devinent pas à grande vitesse. Chaque action (POST, PUT, PATCH, DELETE, hors trafic des agents sur leurs jobs) entre dans le journal d'audit : quand, qui (une empreinte du jeton, jamais le jeton ; `web`, `webhook` ou `anonymous`), depuis quelle adresse, la route, le chemin et la réponse, dans PostgreSQL quand il y en a un (il survit aux redémarrages et au changement de leader). `GET /api/v1/audit`, `runix audit --server URL`. Chaque réponse porte `nosniff`, aucun encadrement, aucun referrer |
| Rétention des artefacts | un artefact expire après le `expire_in:` de son étape (`7d`, `12h`…) ou la rétention du serveur (`--artifact-retention`, 30 jours par défaut, ou `never`) ; au-delà de `--artifact-quota`, les plus anciens expirent d'abord ; les artefacts d'une release sont gardés aussi longtemps qu'elle. Toutes les dix minutes, ou avec `runix artifacts collect` (`POST /api/v1/artifacts/collect`), le serveur fait expirer ce qui est dû (en le disant dans le log du job) et supprime les fichiers qu'aucun artefact ne référence plus, sauf ceux reçus ou demandés dans la dernière heure. Testé avec un vrai agent : expiration, release qui garde ses fichiers, quota qui retire les plus anciens, fichier tout juste reçu conservé |
| Signatures des releases | une release est signée quand elle est publiée (Ed25519, avec une clé que le serveur garde dans `signing.key`, ou `RUNIX_SIGNING_KEY`) : sa version, son dépôt, son commit, son pipeline, sa date de publication et le SHA-256 de chaque fichier. `runix release key` affiche la clé publique (`GET /api/v1/signing-key`) ; `runix release verify VERSION --key CLÉ FICHIERS…` vérifie la signature avec une clé que vous gardez, et que les fichiers sont ceux de la release, octet pour octet (code de sortie 1 sinon). Testé : un fichier ou un commit changé, et la signature ne tient plus |
| SBOM | `runix sbom` (la nouvelle crate `runix-security`) écrit la nomenclature logicielle d'un projet à partir de ses lockfiles (`Cargo.lock`, `package-lock.json` versions 2 et 3) : chaque paquet tiers, sa version exacte, son package URL, son empreinte (SHA-256 pour les crates, l'intégrité npm) et ses dépendances (npm résolu comme Node, depuis le `node_modules` le plus proche), en CycloneDX 1.6 ou SPDX 2.3, en JSON. Vérifiée par les outils officiels : le CycloneDX de ce dépôt (347 crates) par `cyclonedx-cli`, dans un test ; CycloneDX et SPDX d'un vrai projet npm par `cyclonedx-cli` et `spdx-tools` |
| Vulnérabilités | `runix vulns` interroge OSV (osv.dev : avis RustSec, GitHub, npm…) sur chaque paquet des lockfiles : chaque vulnérabilité connue une seule fois, sous tous ses identifiants (RUSTSEC, GHSA, CVE), sa gravité tirée de son vecteur CVSS v3 (score de base calculé comme la spécification) ou de son avis, et les versions qui la corrigent ; code de sortie 1 à partir de `--fail-on` (critique par défaut), si bien qu'un job bloque la release. Testé contre la vraie base OSV. Sur ce dépôt, il trouve 9 avis sur `heapless 0.8`, tiré par le moteur 3D du site (`parry3d` → `rstar 0.13`), dont la correction attend `parry3d` |
| Secrets divulgués | `runix leaks` trouve les identifiants de services connus (AWS, GitHub, GitLab, Slack, Stripe, npm, PyPI, SendGrid, Google, clés privées) dans les fichiers du projet et, avec `--history`, dans chaque commit de chaque branche, avec le commit qui l'a ajouté, même si un commit suivant l'a retiré ; jamais montrés en entier ; `runix:allow` ignore une ligne ; code de sortie 1. Sur le serveur, un identifiant affiché dans le log d'un job est masqué à son arrivée, signalé dans le log et remonté par l'alerte `secrets-in-logs`. Testé : une clé retirée des fichiers retrouvée dans l'historique, une clé affichée par un vrai job jamais conservée. Les fichiers texte de chaque artefact sont vérifiés à leur réception : ce qui est trouvé est gardé avec lui (chemin, ligne, règle, jamais l'identifiant), signalé dans le log, remonté par `secrets-in-artifacts`, et avec `runix server --block-leaks` une telle release n'est pas publiée |
| Pull requests et forks | le webhook Git prend aussi les pull requests (GitHub, Gitea, Forgejo) ouvertes ou mises à jour : le pipeline s'exécute à leur commit de tête, depuis le dépôt d'où elles viennent, quand `pull_request:` accepte leur branche cible. Venue d'un fork, aucun secret n'est jamais donné à un job, quels que soient les secrets définis pour son dépôt, et avec `runix server --isolate-forks` ses jobs ne s'exécutent que dans un conteneur, les autres pas du tout. Le pipeline dit quelle pull request il teste et si elle vient d'un fork. Testé avec un vrai agent et un vrai fork : la pull request du dépôt lui-même reçoit son secret, celle du fork non |
| Status checks | avec un jeton de la forge (`RUNIX_FORGE_TOKEN`), un pipeline démarré par un webhook indique `pending` sur son commit, puis `success`, `failure` (en nommant les jobs en échec) ou `error` (annulé), dans le contexte `runix/NOM`, avec un lien vers le pipeline (`--public-url`) : la pull request l'affiche. GitHub, Gitea et Forgejo acceptent la même requête ; les statuts partent dans l'ordre. Testé avec une forge de substitution et un vrai agent |
| Commentaire de pull request | avec le même jeton, le pipeline d'une pull request écrit un commentaire sur elle à sa fin, et le remplace (sans le répéter) quand la pull request est mise à jour : son résultat et son lien, chaque job avec ses tests et sa couverture, les tests en échec avec leur message, et ce que les analyses ont trouvé dans les logs et les artefacts. Testé avec une forge de substitution et un vrai agent : une exécution rouge puis verte, un seul commentaire |
| Couverture | une étape `coverage:` lit un rapport LCOV (cargo-llvm-cov, grcov, Istanbul/Jest, c8) ou Cobertura XML (coverage.py, cargo-llvm-cov, Istanbul), même après une étape en échec : les lignes exécutées, fichier par fichier, plusieurs rapports d'un job additionnés ; gardée avec le job (base, API) et affichée dans le commentaire de pull request. Testé : les formats tels que leurs outils les écrivent, puis le rapport d'un vrai job jusqu'au commentaire |
| Notifications | `runix server --notify notify.yml` (la nouvelle crate `runix-notifications`) : des canaux de type webhook, Slack, Discord, Teams (Adaptive Card d'un webhook Workflows), Matrix ou email (SMTP, SMTPS), chacun avec ses événements (`failed`, `passed`, `cancelled`, `approval`, `deployment`, `security`, `stuck` : un job qu'aucune machine en ligne ne peut lancer depuis `stuck_after` ; `slow` : un job qui tourne depuis `slow_after` ; tous sauf réussites et annulations par défaut), ou à la place un résumé quotidien ou hebdomadaire (`digest:` : les pipelines terminés et ceux en échec, les déploiements, les validations en attente) et ses pipelines, branches (globs) et environnements. Chaque événement une fois, dans l'ordre, avec un lien vers le pipeline. Testé avec un vrai agent : un échec, une réussite, une validation et une autre branche, chaque canal recevant ce qu'il demande ; et avec un vrai serveur SMTP (Mailpit, dans Docker) : un job bloqué et un échec, par email, une seule fois ; et un résumé qui compte trois pipelines, un job lent signalé une seule fois |
| Politiques des releases | une release trouve sa SBOM parmi les artefacts de son pipeline (le premier fichier JSON CycloneDX ou SPDX), et sa signature la couvre. `runix server --require-sbom` : pas de SBOM, pas de publication. `--block-vulnerabilities critical` (ou high, medium, low) : ses paquets sont vérifiés auprès d'OSV à la publication, et une vulnérabilité connue de ce niveau l'arrête, nommée dans le refus ; OSV injoignable, rien n'est publié. `runix release verify` montre la SBOM signée avec elle. Testé avec un vrai agent et un OSV de substitution : sans SBOM, avec une faille critique et OSV en panne, refusée ; avec une SBOM saine, publiée et signée |
| Documentation | [`docs/`](docs/README.md) : un démarrage rapide sur un ordinateur, le format des workflows, chaque commande de `runix`, chaque route de l'API, et l'exploitation d'un serveur (base de données, fichiers, agents, cluster, observabilité, limites et audit, RUNIX LAB). Vérifiée par les tests : chaque workflow de ses exemples est lu par le parseur de workflows, chaque ligne de commande `runix` par le parseur de la ligne de commande, chaque commande de `runix` est documentée, et la table de l'API nomme chaque route du code, pas une de plus, chacune demandée à un vrai serveur. En anglais |
| [`crates/runix-cache`](crates/runix-cache) | le cache qui s'explique : un job avec `cache: true` (ou `cache: { inputs: ['src/**', Cargo.lock] }`) réutilise son résultat précédent quand ses étapes et ses fichiers d'entrée n'ont pas changé, sur le même système et la même architecture, artefacts compris. Chaque hit et chaque miss est écrit dans son log, avec la raison (`src/a.rs changed`, `its steps changed since run #12`) et le temps gagné ; les entrées expirent après 30 jours, 1000 au plus sont gardées |
| [`crates/runix-db`](crates/runix-db) | la base du serveur : PostgreSQL 18 via SQLx, son schéma en migrations appliquées à la connexion (agents avec seulement le SHA-256 de leur secret, pipelines avec leur plan, jobs, lignes de log) ; testée contre un vrai PostgreSQL dans Docker |
| [`crates/runix-cli`](crates/runix-cli) | la commande `runix` : `server`, `agent run --server URL`, `pipeline submit --server URL --wait` (le jeton dans `RUNIX_TOKEN`), `agent status` (le profil de cette machine, aussi en JSON), `pipeline inspect --here` (si cette machine peut exécuter chaque job, et sinon pourquoi), `init`, `validate`, `pipeline inspect` (le plan, aussi en JSON), `pipeline run` (code de sortie 0 réussi ou hybride, 1 en échec, 3 en attente d'approbation), `pipeline list` (les runs, enregistrés dans `.runix/runs/<n>/run.json`), `pipeline retry` (relance ce qui n'est pas passé, avec le workflow tel qu'il était, en réutilisant les jobs réussis), `job logs` |

```sh
cargo run -p runix-cli -- init                       # .runix/pipeline.yml
cargo run -p runix-cli -- validate                   # ✓ workflow valid · 3 jobs · 3 stages · DAG acyclic
cargo run -p runix-cli -- pipeline inspect --branch dev
cargo run -p runix-cli -- pipeline run                 # logs dans .runix/runs/, artefacts dans .runix/artifacts/

# Un serveur, un agent, et le pipeline de ce dépôt qui lui est envoyé
export RUNIX_TOKEN=$(openssl rand -hex 24)
cargo run -p runix-cli -- server --database postgres://… &         # http://127.0.0.1:7878, sans --database : en mémoire
cargo run -p runix-cli -- agent run --server http://127.0.0.1:7878 &
cargo run -p runix-cli -- pipeline submit --server http://127.0.0.1:7878 --wait
```

Ce dépôt décrit son propre pipeline au format RUNIX, dans
[`.runix/pipeline.yml`](.runix/pipeline.yml), et la CI le vérifie avec `runix validate`.

## Le site

Écrit uniquement en Rust, avec [Paquets](https://github.com/maxlestage/Paquets) :

| | |
|---|---|
| Serveur | une `paquets::App` : des pages rendues par le serveur, avec leurs balises SEO et une Content-Security-Policy stricte |
| Navigateur | un bundle WebAssembly compilé depuis la même crate : les îlots (menu, pipeline en direct, laboratoire en direct, pipeline Apple, agent Mac, onglets de workflow, terminal) et les animations |
| Styles | écrits en Rust eux aussi (`src/server/style.rs`), servis sur `/site.css` |
| Langues | anglais, français et espagnol : une traduction manquante ne compile pas |
| Mobile first | conçu d'abord pour un téléphone ; rien ne défile jamais sur le côté |
| Installable | une PWA : un manifeste par langue, un service worker hors ligne, des icônes |
| Export statique | `runix-site export dist` écrit tout le site en fichiers, pour GitHub Pages |

| Chemin | Page |
|---|---|
| `/` | renvoie vers `/en/`, `/fr/` ou `/es/` (la langue du navigateur) |
| `/{lang}/` | présentation : vision, pipeline en direct, workflows, runners, sandbox, cache, sécurité, fonctionnalités phares, CLI, déploiement |
| `/{lang}/platform/` | les vingt-neuf modules |
| `/{lang}/lab/` | RUNIX LAB : toute une infrastructure CI sur un ordinateur, de vrais conteneurs Linux et des machines simulées, avec un parc en direct à casser |
| `/{lang}/apple/` | le pipeline Apple : trois moteurs d'exécution, ce qui tourne réellement sous Linux, et ce qui exige un Mac |
| `/{lang}/mac/` | le Mac Native Runner : un agent natif fait de votre Mac une vraie machine de build, avec ses pools et sa sécurité |
| `/{lang}/architecture/` | services, stack, monorepo, principes |
| `/{lang}/roadmap/` | les douze phases |

## Le lancer

```sh
./heroku-build.sh                  # le serveur et le bundle du navigateur (pkg/)
target/release/runix-site          # http://localhost:3000 (PORT pour changer)
```

Les contrôles, ceux de la CI :

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo clippy --lib --target wasm32-unknown-unknown -- -D warnings
cargo test
```

## Tout depuis un téléphone

Trois workflows GitHub font le travail. Rien ne demande un ordinateur.

| Workflow | Quand | Fait |
|---|---|---|
| [`ci.yml`](.github/workflows/ci.yml) | à chaque push | formatage, Clippy (serveur et WebAssembly), tests, export statique ; quand tout est vert, **fusionne la branche dans `master`** (sauf les branches nommées `wip/...`), puis lance les deux déploiements |
| [`pages.yml`](.github/workflows/pages.yml) | après chaque fusion, à chaque push sur `master`, à la main | exporte le site et le publie sur GitHub Pages |
| [`heroku.yml`](.github/workflows/heroku.yml) | après chaque fusion, à chaque push sur `master`, à la main | déploie `master` sur Heroku par l'API de la plateforme Heroku |

Deux réglages à faire une fois, dans l'application GitHub ou le site mobile :

1. **GitHub Pages** : *Settings → Pages → Build and deployment → Source* → **GitHub
   Actions**. Puis *Actions → Deploy to GitHub Pages → Run workflow*.
2. **Heroku** : *Settings → Secrets and variables → Actions → New repository secret*,
   nommé `HEROKU_API_KEY` (Heroku → *Account settings* → *API Key* → *Reveal*). Puis
   *Actions → Deploy to Heroku → Run workflow*. L'application est `runix` (variable
   `HEROKU_APP_NAME` pour en changer).

Tant qu'ils ne sont pas faits, les deux workflows disent ce qui manque et s'arrêtent, en vert.

### Heroku

L'application est construite par le [buildpack emk/rust](https://elements.heroku.com/buildpacks/emk/heroku-buildpack-rust)
sur la pile heroku-26 : [`RustConfig`](RustConfig) installe Rust,
[`heroku-build.sh`](heroku-build.sh) compile le serveur et le bundle du navigateur, le
[`Procfile`](Procfile) le démarre. [`app.json`](app.json) la décrit pour le bouton
*Deploy to Heroku* :
`https://heroku.com/deploy?template=https://github.com/maxlestage/RUNIX`.

À la main, sur une application existante : *Settings → Buildpacks → Add buildpack* → `emk/rust`.

## Crédits

Conçu et développé par Maxime Nathan Lestage, dans la même famille de projets Rust que
[Paquets](https://github.com/maxlestage/Paquets), [Active](https://github.com/maxlestage/Active),
[Vitesse](https://github.com/maxlestage/Vitesse), [Securite](https://github.com/maxlestage/Securite),
[Memoire](https://github.com/maxlestage/Memoire) et [Nuage DB](https://github.com/maxlestage/Nuage).

La licence de RUNIX reste à définir (open source ou modèle hybride).
