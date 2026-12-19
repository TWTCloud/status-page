# Configurer une instance neuve

[Read the English guide](onboarding.en.md)

## Démarrer l’image

Sur l’hôte Docker, lancez l’image `main` avec un volume nommé neuf.

```bash
docker run -d --pull always --name status-page --restart unless-stopped \
  --read-only --cap-drop ALL --security-opt no-new-privileges:true \
  --sysctl 'net.ipv4.ping_group_range=65532 65532' \
  --publish 127.0.0.1:8787:8788 \
  --mount type=volume,source=status-page-data,target=/var/lib/status-page \
  ghcr.io/twtcloud/status-page:main
```

Depuis un checkout du dépôt, l’[exemple Compose](../../examples/compose.yaml)
utilise la même image et la même adresse.

```bash
docker compose -f examples/compose.yaml up -d --wait --pull always
docker compose -f examples/compose.yaml logs status-page
```

## Ouvrir l’assistant

1. Avec `docker run`, lisez `docker logs status-page`. Dans les journaux,
   repérez l’événement `setup_code` et gardez la valeur `code` privée.
   L’événement `setup_certificate` indique l’empreinte du certificat dans
   le champ `sha256`.
2. Sur l’hôte Docker, ouvrez [https://127.0.0.1:8787](https://127.0.0.1:8787).
   Le navigateur signale le certificat auto-signé. Dans les détails du
   certificat, comparez son empreinte SHA-256 avec celle des journaux.
   Acceptez l’exception locale si elles correspondent.
3. Saisissez le code, choisissez la langue et vérifiez l’adresse publique
   proposée. Pour un accès local, conservez cette adresse et laissez la
   liste des proxys vide. Indiquez l’adresse e-mail du premier administrateur,
   un mot de passe d’au moins 15 caractères, un fuseau horaire et le nom de
   l’organisation.
4. Selon vos besoins, configurez SMTP, Telegram, un fournisseur OpenID
   Connect, un premier moniteur ou une page publique. Le relais SMTP peut
   envoyer un message de test. Vérifiez le récapitulatif, terminez et
   connectez-vous avec le compte créé.

Le code expire au bout de 30 minutes et sert une seule fois. S’il expire ou
si vous perdez la session du navigateur avant de terminer, relancez le
conteneur avec `docker restart status-page` et lisez le dernier code dans
les journaux. Avec Compose, utilisez
`docker compose -f examples/compose.yaml restart status-page`.

## Modifier les réglages

Depuis le sélecteur d’organisations, ouvrez **Réglages de la plateforme**
pour l’adresse publique, les proxys de confiance, SMTP, l’API Telegram et
OIDC. Les réglages du compte permettent de modifier la langue. Les écrans
de l’organisation donnent accès à ses détails, ses canaux de notification,
ses moniteurs et ses pages.

Conservez le volume nommé pour les mises à jour. Les sauvegardes couvrent
les réglages SQLite. Gardez `instance.key` pour restaurer les secrets
chiffrés. Voir la [sauvegarde et la restauration](phase3-backups.md).

Si l’instance a déjà un administrateur ou un fichier monté dans
`/etc/status-page/settings.json`, utilisez la connexion habituelle. Conservez
la publication de port existante lors d’une mise à jour avec ce fichier.
Pour un nouveau déploiement par fichier, publiez `127.0.0.1:8787:8787` si un
proxy HTTPS tourne sur l’hôte Docker, puis créez le premier compte avec
`create-admin`. Les valeurs définies par le fichier affichent leur source
et restent en lecture seule dans le navigateur. Voir les [réglages et le
stockage dans le README](../../README.md#settings-and-storage).
