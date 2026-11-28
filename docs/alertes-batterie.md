# Alertes de batterie dans BatteryHub

Ouvrez le menu BatteryHub d’un clic droit, choisissez le périphérique puis **Alertes de batterie…**. Les réglages sont enregistrés pour ce périphérique dans le registre Windows du compte courant.

## Réglages

| Réglage | Par défaut |
| --- | --- |
| Notification Windows de batterie faible | Activée à 5 %. Un ancien réglage de désactivation est conservé. |
| Alerte par vibration | Désactivée |
| Seuil de vibration | 40 % |
| Nombre de vibrations | 2 |
| Intensité des deux moteurs | 65 % (42 598 sur 65 535) |
| Durée de chaque vibration | 250 ms |
| Intervalle entre les vibrations | 200 ms |
| Répétition | 5 min. Saisissez 0 pour une seule séquence par décharge. |

Le seuil de la notification est indépendant du seuil d’affichage en rouge. Les deux alertes se déclenchent quand une lecture est inférieure ou égale à leur seuil. Le pilote de la Vader 5 Pro fournit les paliers 0, 20, 40, 60, 80 et 100 %. Par exemple, avec un seuil à 45 %, l’alerte se déclenche dès la lecture de 40 %. Le pourcentage affiché dans la notification est celui de la lecture.

Une notification Windows déjà affichée se réarme après une mesure de charge, une mesure « pleine », ou une remontée d’au moins cinq points au-dessus du seuil (plafond à 100 %). Une déconnexion seule ne la réarme pas. Cet état de décharge est conservé pendant l’exécution de BatteryHub. La première mesure après un redémarrage peut donc signaler à nouveau un périphérique déjà faible. Les vibrations répétées utilisent une mesure fraîche, y compris si la fréquence d’actualisation générale est supérieure à l’intervalle de répétition.

## Procédure de test manuel sous Windows

1. Quittez l’instance de BatteryHub déjà ouverte depuis son menu, puis lancez l’exécutable Windows x64 de cette compilation. Allumez la Vader 5 Pro et vérifiez que le menu affiche **Flydigi Vader 5 Pro** avec son niveau de batterie.
2. Ouvrez ses **Alertes de batterie…** et cliquez sur **Tester la vibration**. Vérifiez deux impulsions de 250 ms espacées de 200 ms, puis l’arrêt des moteurs. Modifiez la durée ou le nombre d’impulsions et relancez le test. Le bouton utilise la saisie courante même si l’alerte automatique est désactivée.
3. Activez la vibration automatique. Avec la manette sur batterie à moins de 100 %, définissez un seuil au moins égal au palier affiché et une répétition de 1 minute. Enregistrez. Vérifiez le premier déclenchement après l’actualisation, puis un second après environ une minute si le niveau est toujours bas. Redémarrez BatteryHub et vérifiez les valeurs sauvegardées.
4. Pendant une séquence de test, fermez la boîte de dialogue ou débranchez le récepteur, puis vérifiez l’arrêt des moteurs. Reconnectez-le et relancez le test. Branchez ensuite la manette pour la charger et vérifiez que la répétition automatique cesse après la lecture de l’état de charge.
5. Si vous avez une seconde manette XInput, allumez-la avant la Vader puis relancez le test. Vérifiez que seule la Vader vibre. Recommencez après avoir inversé l’ordre de connexion. Si deux emplacements présentent le même identifiant matériel et que le test est refusé, débranchez la seconde manette pour continuer.
6. Sur la souris ou le HyperX, réglez la notification à un seuil au moins égal au niveau actuel, sans modifier le seuil de couleur. Activez les notifications BatteryHub dans Windows et actualisez les périphériques. Vérifiez qu’un seul avertissement est affiché malgré plusieurs actualisations. Si deux périphériques deviennent faibles à la même actualisation, vérifiez l’affichage successif des avertissements. Rechargez un périphérique pour vérifier le réarmement lors de sa prochaine décharge.
7. Dans un jeu qui produit ses propres vibrations, vérifiez qu’une alerte est perceptible et que les effets du jeu reprennent. Le résultat dépend de la fréquence à laquelle le jeu actualise ses commandes de vibration.

## Association XInput et comportement en jeu

BatteryHub réutilise le VID/PID du pilote de batterie et compare les quatre emplacements de `xinput1_4.dll` via la fonction de capacités étendues (ordinal 108), déjà utilisée dans le dépôt. Il faut une correspondance unique. Si le pilote XInput expose un identifiant différent, si l’extension est indisponible, ou si plusieurs manettes correspondent, le test affiche la raison du refus. L’association est vérifiée de nouveau avant chaque impulsion. Ce choix évite de cibler un emplacement fixe ou de confondre une manette avec un contrôleur virtuel d’identifiant différent. [Implémentation XInput de SDL](https://github.com/libsdl-org/SDL/blob/main/src/joystick/windows/SDL_xinputjoystick.c) · [Détection de la Vader 5 Pro dans SDL](https://github.com/libsdl-org/SDL/commit/7c840e0)

XInput fournit une commande de vitesse des moteurs, sans lecture de la vibration courante ni mélange entre applications. BatteryHub et le jeu peuvent donc écraser temporairement leurs commandes respectives, y compris lorsque BatteryHub remet les moteurs à zéro. La séquence tourne sur un thread dédié. BatteryHub demande l’arrêt à la fin de chaque impulsion et en cas d’annulation, avec de nouvelles tentatives si Windows renvoie une erreur. Une fois le matériel inaccessible ou le processus tué de force, la remise à zéro dépend de Windows, du pilote et de la manette. [Documentation de XInputSetState](https://learn.microsoft.com/en-us/windows/win32/api/xinput/nf-xinput-xinputsetstate)

## Compilation

Le dépôt reste sous GPL-3.0-or-later. Avec Rust MSVC et le SDK Windows, exécutez `cargo test --locked` puis `cargo build --locked --release --bin batteryhub-taskbar`. L’exécutable autonome est produit dans `target\release\batteryhub-taskbar.exe`.
