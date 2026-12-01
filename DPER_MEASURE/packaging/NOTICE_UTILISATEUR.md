# DPER_Measure — installation Windows x64

Installer le runtime Microsoft Visual C++ v14 x64 fourni par Microsoft avant
de lancer l'installateur. Celui-ci vérifie sa présence et exige les droits
administrateur. Le pilote de votre caméra doit également être installé.

Le package contient l'application, cette notice, la licence et la mire numérique
de démonstration. Les icônes des onglets sont embarquées dans l'application.
Aucune photo de pièce, aucun projet ni rapport utilisateur n'est fourni.

Certaines fonctions demandent des outils externes accessibles dans PATH :

| Fonction | Prérequis externe |
| --- | --- |
| Lire le texte ou les tracés du plan PDF | Poppler. `pdftotext` pour le texte, `pdftocairo` pour les tracés vectoriels et `pdftoppm` pour le rendu des pages. |
| Reconnaître le texte d’une image ou d’un PDF scanné | Tesseract avec sortie TSV et données de langues `fra` et `eng`. |
| Enregistrer ou convertir une vidéo en MP4 | FFmpeg avec encodeur `libx264`. |

Ces outils ne sont pas inclus. Les installer séparément depuis leurs sources
officielles. Fermer et rouvrir DPER_Measure après une modification de PATH.
Sans Tesseract, l’OCR est indisponible. Le texte d’un PDF vectoriel reste
exploitable avec Poppler. Sans FFmpeg, l’enregistrement MP4 est indisponible
et le time-lapse conserve ses trames PNG. L’ouverture et la sauvegarde
d’images ainsi que l’export des rapports restent accessibles.

## Caméras USB

- **Panasonic Lumix S5 II** — Placer `Lmxptpif.dll` du SDK Panasonic à côté de
  `dper_measure.exe` ou définir `DPER_MEASURE_LUMIX_SDK` avec son chemin complet.
  Sélectionner **PC (Tether)** sur le boîtier et fermer LUMIX Tether avant de
  démarrer le flux. **Capture → Photo Lumix…** transfère le JPEG original du
  boîtier. La résolution du Live View dépend du profil accepté par le SDK.
- **Smartphone Android** — Utiliser Android 12 ou plus récent, ADB et FFmpeg
  dans `PATH`, ainsi que `scrcpy-server-v4.0` à côté de l’exécutable ou indiqué
  par `DPER_MEASURE_SCRCPY_SERVER`. Autoriser le débogage USB sur le téléphone.
  Dans **Caméra → Smartphone**, actualiser les sources, puis choisir
  **Smartphone Android (USB)**. Le flux demande la 4K à 30 i/s et essaie le
  Full HD si la 4K ne démarre pas.

Après installation, lancer DPER_Measure depuis le menu Démarrer. Utiliser le
parcours guidé et la mire de démonstration pour découvrir les fonctions.
Cette mire est fictive et ne remplace pas un étalon physique.

Pour une mesure physique, conserver un étalonnage indépendant, vérifier les
contours et suivre le protocole de qualification de la méthode. Un tracé
géométrique, une copie ou une valeur nominale du plan ne valide pas une pièce.

Sauvegarder les projets et rapports dans votre dossier Documents, en dehors
du dossier d'installation. La désinstallation se fait depuis les applications
Windows ; conserver une sauvegarde de vos projets avant toute mise à jour.
