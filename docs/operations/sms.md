# SMS par passerelle HTTPS · SMS over HTTPS

## Français

Dans **Notifications → Passerelle SMS**, renseignez l’URL HTTPS de la
passerelle et sa clé, envoyée dans l’en-tête `Authorization: Bearer`. Choisissez
les noms des champs JSON du numéro et du message. Vous pouvez ajouter des
champs JSON fixes sans valeur confidentielle. La passerelle doit accepter
un POST JSON. Elle doit conserver la clé de déduplication envoyée dans
l’en-tête que vous indiquez, par exemple `Idempotency-Key`, pendant 24 heures
au moins. Chaque reprise envoie la même clé. Une réponse 2xx accepte le
message. Les erreurs réseau, les réponses 429 et les réponses 5xx donnent
lieu à une reprise. La politique de sortie de l’instance s’applique à
l’adresse. Les redirections sont refusées.

Indiquez les préfixes autorisés, chacun avec son signe `+`, et la limite
quotidienne de votre organisation. La limite couvre toutes ses pages et ses
canaux SMS, ainsi que les codes et les essais. Chaque tentative réserve une
place dans le quota du jour UTC. Lorsque la limite est atteinte, une alerte est
mise en file pour les canaux d’équipe par défaut actifs qui fonctionnent sans
SMS. La console affiche également l’alerte.

Dans les abonnements d’une page publiée, activez les SMS et invitez un numéro
au format international. Le lien du SMS mène à une page où la personne saisit
le code, valable 24 heures. Elle reçoit ensuite le début et la fin des
incidents de cette page. Elle peut arrêter les messages depuis leur lien de
désabonnement. Vous pouvez aussi supprimer le numéro dans la console.

Pour l’essai, saisissez votre numéro puis choisissez **Essayer par SMS**.
Le message d’essai est mis en file après la confirmation du code. Pour un
canal d’équipe, invitez un numéro en cochant **Inviter aux alertes d’équipe**,
puis recopiez son identifiant confirmé dans un canal de type **SMS**. Désactiver
les SMS pour une page suspend aussi les alertes d’équipe liées à ses contacts.

Les numéros et la clé sont chiffrés dans SQLite. Conservez la clé d’instance
avec vos sauvegardes. Une modification de la configuration de la passerelle
annule les reprises en cours pour éviter qu’un message parte deux fois.

## English

Under **Notifications → SMS gateway**, enter the gateway’s HTTPS URL and its
key, sent in the `Authorization: Bearer` header. Choose the JSON field names
for the number and message. You can add fixed JSON fields without confidential
values. The gateway must accept a JSON POST. It must keep deduplication keys
sent in the header you select, such as `Idempotency-Key`, for at least 24
hours. Every retry sends the same key. A 2xx response accepts the message.
Network errors and responses with status 429 or 5xx are retried. The
instance’s outbound policy applies to the address. Redirects are refused.

Set the allowed prefixes, each starting with `+`, and the daily limit for
your organisation. The limit covers all its pages and SMS channels, as well
as codes and tests. Every attempt reserves one slot in the UTC day’s quota.
When the limit is reached, an alert is queued for enabled default team
channels that work without SMS. The console displays the alert too.

In the subscription settings of a published page, enable SMS and invite a
number in international format. The SMS link opens a page where the person
enters the code, which is valid for 24 hours. They then receive the start and
end of incidents on that page. They can stop messages from the unsubscribe
link. You can also remove the number in the console.

To try it, enter your own number and select **Send an SMS test**. The test
message is queued after you confirm the code. For a team channel, invite a
number with **Invite to team alerts** selected, then copy its confirmed ID
into an **SMS** channel. Disabling SMS for a page also pauses team alerts to
that page’s contacts.

Numbers and the key are encrypted in SQLite. Retain the instance key with
your backups. Changing the gateway configuration cancels in-progress retries
to avoid retrying a message through a different connection.
