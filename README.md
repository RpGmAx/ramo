<p align="center">
  <img src="assets/ramo.svg" width="120" alt="Icône de Ramo : un rameau d'olivier, trois feuilles et trois olives, sur fond ocre">
</p>

<h1 align="center">Ramo</h1>

<p align="center">
  L'outil git qui va avec votre agent de code : la branche, Fetch et Sync, les worktrees
  et les PR de vos dépôts, et le ménage de tout ce qui est mergé, dans une petite fenêtre
  plutôt qu'un IDE.
</p>

<p align="center">
  <img src="docs/screenshot.png" width="640" alt="La fenêtre : deux sources, un workspace de quatre dépôts et un dépôt seul, avec leurs branches, leurs fichiers modifiés et leurs worktrees">
</p>

## Pourquoi

Avec un agent comme Claude Code, Gemini CLI ou Codex, le code s'écrit dans le terminal :
on décrit, l'agent écrit, on relit. L'IDE n'est plus l'endroit où l'on travaille, et
l'ouvrir rien que pour voir sur quelle branche on est, récupérer les derniers commits ou
pousser les siens, c'est sortir l'artillerie lourde pour trois clics.

Ramo est l'autre moitié de ce duo : un outil git très léger, qui s'ouvre en
une fraction de seconde et ne fait que ce qu'il reste à faire à la main. Voir où en est
chaque dépôt, changer de branche, Fetch et Sync. Et surtout suivre les worktrees que
créent les agents pour travailler en parallèle : leur état, leur PR, la possibilité d'en
tester un sur votre environnement local en un clic, puis de tailler d'un coup les
worktrees et les branches dont la PR est mergée.

Pas de commit, de staging ni de diff : c'est le travail de l'agent (ou le vôtre, dans le
terminal).

## Ce qu'il fait

- **Plusieurs sources** dans la même fenêtre, chacune un dossier git ou un workspace,
  chacune dans sa section ; « Gérer », en haut, en ajoute ou en retire.
- **Un dépôt par ligne**, avec un liseré de couleur qui donne l'état d'un coup d'œil :
  vert à jour, ambre en retard, cyan en avance, violet branche non publiée, rouge erreur.
- **La branche**, en grand, ouvre la liste des branches locales puis distantes (avec un
  filtre) ; choisir une branche distante crée la branche locale qui la suit.
  « Supprimer les mergées », en haut de cette liste, fait le ménage des branches
  locales dont la PR est mergée.
- **Sync** porte les compteurs (« Sync ↓2 », « Sync ↑1 », « Publier ») et fait ce que fait
  VS Code : `git pull` puis `git push`, ou `git push -u origin <branche>` pour publier.
  **Fetch** fait un `git fetch --prune`.
- **Les fichiers modifiés** se déplient sous le dépôt, avec leur statut et le nombre de
  lignes ajoutées ou retirées ; un clic ouvre le fichier. « Supprimer les modifications »
  remet le dépôt au dernier commit (fichiers modifiés restaurés, nouveaux fichiers
  supprimés), et la croix d'une ligne fait de même pour ce fichier seul, après confirmation.
- **Les worktrees** se déplient avec le bouton « Worktrees N », à côté de Fetch : leur
  branche, leur état, la date de leur dernière modification (en ambre au-delà de deux semaines) et l'état de leur PR.
  - « Tester ici » passe la branche du worktree dans le checkout principal, pour la
    tester là où tourne votre environnement local ; « Rendre » remet tout en place.
  - La corbeille supprime le worktree après confirmation, et sa branche si on le
    souhaite (proposé d'office quand la PR est mergée).
  - « Supprimer les mergés » fait le ménage d'un coup parmi les worktrees dont la PR
    est mergée : chacun a sa case, cochée sauf s'il a des modifications non commitées,
    et leurs branches partent avec. La confirmation dit l'espace disque libéré.
- **Les PR GitHub** de vos branches s'affichent (via `gh`), cliquables.
- **Le nom du dépôt** ouvre sa page GitHub.
- **Nettoyer**, à côté de « Tout fetch », fait ces deux ménages dans tous les dépôts
  d'un coup : les worktrees mergés et les branches mergées.
- La fenêtre prend la hauteur de son contenu, sans dépasser celle de l'écran.
- Un fetch à l'ouverture puis toutes les 5 minutes ; l'état se rafraîchit toutes les
  5 secondes. Thème clair ou sombre selon le système.

## Installation

Téléchargez le fichier de votre système dans les
[Releases](../../releases) (quand il y en a), ou construisez-le (voir plus bas).

| Système | Fichier | Remarque |
| --- | --- | --- |
| Linux | `ramo-x86_64.AppImage` | rendez-le exécutable, lancez-le ; il s'ajoute au menu des applications |
| Windows | `ramo-x86_64.exe` | un seul fichier, sans installation |
| macOS | `ramo-macos.dmg` | app universelle, non notarisée : au premier lancement, clic droit › Ouvrir |

Il faut `git`, et [`gh`](https://cli.github.com/) connecté pour voir les PR.

## Utilisation

Au premier lancement, choisissez un dossier git, ou un fichier `.code-workspace` pour
suivre tous ses dossiers. « Gérer », en haut de la fenêtre, ajoute d'autres sources ou en
retire ; la liste est retenue dans `~/.config/ramo/config.json`.

```bash
ramo-x86_64.AppImage --source ~/projets/mon-workspace.code-workspace --source ~/projets/outil
```

`--source`, autant de fois que voulu, ouvre ces dossiers ou ces workspaces sans toucher
aux sources enregistrées.

## Construire

Rust stable (édition 2024).

```bash
cargo run                     # lancer en développement
cargo test                    # les tests (git doit être installé)

scripts/package.sh            # le paquet du système courant, dans dist/
scripts/package.sh linux      # AppImage (appimagetool et rsvg-convert requis)
scripts/package.sh windows    # .exe : sous Windows (Git Bash), ou depuis Linux avec
                              #   mingw-w64 et `rustup target add x86_64-pc-windows-gnu`
scripts/package.sh macos      # .dmg universel : sur un Mac uniquement
scripts/package.sh all        # tout ce que la machine sait construire
scripts/make-icons.sh         # régénère les icônes depuis assets/ramo.svg
```

Le workflow GitHub `package` construit les trois paquets, chacun sur son système : en
lancement manuel, ou en poussant un tag `v*`, qui publie aussi une release.

Les choix de conception sont décrits (en anglais) dans [docs/design.md](docs/design.md).

## Crédits

La police [Fira Sans](https://github.com/mozilla/Fira) est sous licence SIL Open Font
License ([assets/fonts/OFL.txt](assets/fonts/OFL.txt)).
