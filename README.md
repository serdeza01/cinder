# cinder

Mod local pour **Discord Phoenix**, le client Discord natif écrit en Rust. C'est un peu Vencord, mais sans injection : le binaire de Phoenix n'est jamais modifié.

> ⚠️ Les clients modifiés sont contraires aux conditions d'utilisation de Discord. Utilise cinder à tes risques, sur ton propre compte.

## Fonctionnalités

| Plugin | Ce qu'il fait |
| --- | --- |
| **Message logger : modifications** | Les anciennes versions d'un message modifié s'affichent au-dessus, en petit texte gris. |
| **Message logger : suppressions** | Un message supprimé reste visible, en rouge (bloc ```` ```ansi ````). Ses pièces jointes restent visibles grâce au cache local. |
| **Typing silencieux** | Personne ne voit « … est en train d'écrire » quand tu écris, en serveur comme en MP. |
| **Typing dans la liste** | Dans la liste des MP : « ✍️ écrit… » dans le statut de la personne qui t'écrit, et ✍️ devant le nom d'un groupe où quelqu'un écrit. |
| **Indicateur d'appareil** | 💻 PC, 📱 mobile, 🌐 web, 🎮 console, ajoutés au statut personnalisé (liste des MP, membres, profil). |
| **Groupes en commun** | Le profil d'une personne liste les groupes privés que vous avez en commun (ajouté à la fin de sa bio). |

> Phoenix dessine son interface en natif (GPUI) : impossible d'y injecter du CSS ou des icônes comme Vencord. cinder passe donc par ce que Discord sait déjà afficher (blocs de code colorés, petit texte, statut personnalisé, nom de groupe).

Tout est conservé après un redémarrage : les messages supprimés sont réinsérés dans l'historique quand Phoenix le recharge, et les modifications faites pendant que Phoenix était fermé sont détectées.

## Comment ça marche

Phoenix est en Rust compilé, donc impossible de patcher son code à la volée comme Vencord le fait avec le JavaScript d'Electron. cinder agit donc sur le réseau :

```
Phoenix ──--proxy-server──▶ cinder (127.0.0.1:47815) ──▶ discord.com / gateway.discord.gg / CDN
                               │
                               ├─ gateway : décompresse (zstd/zlib), plugins, recompresse
                               ├─ API     : /typing bloqué, historique et profils modifiés
                               └─ CDN     : copie locale des pièces jointes
```

- cinder lance `phoenix-x.y.z\Discord.exe` avec l'option `--proxy-server` (Phoenix ignore `HTTPS_PROXY` quand il passe par le lanceur Discord). **Seul Phoenix** passe par le proxy : les réglages proxy de Windows ne sont pas modifiés.
- Le `READY` de Phoenix ne contient pas les salons privés (ils sont dans son cache local). cinder charge donc la liste via `GET /users/@me/channels` en reprenant les en-têtes de Phoenix. Le token reste en mémoire et ne part que vers discord.com.
- Pour lire le trafic de Phoenix, cinder crée une autorité de certification locale et l'installe pour ton utilisateur Windows. Cette CA porte une **contrainte de noms** : elle ne peut signer que pour `discord.com`, `discord.gg`, `discordapp.com` et `discordapp.net`. Même si sa clé fuitait, elle ne permettrait d'intercepter aucun autre site.
- Tout autre domaine (voix `*.discord.media`, connexion par QR code, etc.) traverse le proxy sans être déchiffré.
- Le token et les en-têtes ne sont jamais écrits dans les logs. Les messages enregistrés restent en local (`%APPDATA%\cinder\messages.sqlite`).

## Installation

Prérequis : Windows, Discord Phoenix installé, [Rust](https://rustup.rs) avec les Build Tools C++.

```powershell
cargo build --release
.\target\release\cinder.exe install-ca
```

Windows demande de confirmer l'installation du certificat « Cinder Local CA (domaines Discord uniquement) ».

> Si **Smart App Control** est actif, Windows bloque les exécutables non signés (dont la compilation Rust et `cinder.exe`).

## Utilisation

1. Quitte complètement Phoenix (clic droit sur l'icône près de l'horloge > Quitter).
2. Lance `cinder.exe` (double-clic ou `cinder run`).

cinder démarre le proxy, lance Phoenix et s'arrête tout seul quand tu fermes Phoenix.

| Commande | Effet |
| --- | --- |
| `cinder run` | Proxy + lancement de Phoenix (commande par défaut) |
| `cinder run --restart` | Ferme Phoenix s'il est ouvert, puis le relance via le proxy |
| `cinder run --no-launch` | Proxy seul |
| `cinder -v run` | Logs détaillés (routes et événements, jamais leur contenu) |
| `cinder config` / `cinder paths` | Affiche la config / les chemins |
| `cinder uninstall-ca` | Retire le certificat |

## Configuration

`%APPDATA%\cinder\config.toml`, créé au premier lancement :

```toml
[message_logger]
enabled = true
log_edits = true
log_deletes = true
ignore_self = true          # tes propres messages ne sont pas gardés
ignore_bots = false
log_guilds = true           # false = MP et groupes seulement
deleted_style = "ansi"      # rouge ; "subtext" (texte normal + mention) ; "diff"
max_history = 5
retention_days = 14         # messages ni modifiés ni supprimés
log_retention_days = 180    # messages modifiés ou supprimés
ignored_channels = []
ignored_guilds = []

[attachments]
cache = true
prefetch_dms = true         # garde les pièces jointes des MP dès leur réception
prefetch_guilds = false
max_file_mb = 25
max_cache_mb = 2048

[silent_typing]
enabled = true

[mutual_groups]
enabled = true

[platform_indicators]
enabled = true

[typing_indicator]
dms = true                  # « ✍️ écrit… » dans le statut
groups = true               # ✍️ devant le nom du groupe

[launcher]
channel = "stable"          # "ptb", "canary"
launch_via = "app"          # lance phoenix-x.y.z\Discord.exe ("launcher" : passe par le lanceur, le proxy peut être ignoré)
close_discord_on_exit = true
```

## Limites

- Un message supprimé n'est récupérable que si cinder l'a vu passer (reçu en direct ou chargé dans l'historique).
- Une pièce jointe supprimée n'est visible que si elle a été affichée, ou préchargée (MP), avant la suppression.
- Les groupes en commun s'affichent dans la bio du profil : Phoenix n'a pas d'emplacement dédié.
- Sans cinder, Phoenix fonctionne normalement mais sans les plugins.

## Désinstallation

```powershell
cinder uninstall-ca
Remove-Item -Recurse "$env:APPDATA\cinder", "$env:LOCALAPPDATA\cinder"
```
