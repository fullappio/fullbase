---
date: 2026-12-04
type: amelioration
cible: deploy/deploy-api.sh (contrôle de fumée après déploiement)
statut: integre
---

## Observation

Au passage de Vocostar sur `api.vocostar.com`, le déploiement de `main`
(`9e0159134a`) a échoué : le contrôle de fumée `curl https://$API_HOST/v1/health/version`
répondait `000` alors que l'API servait déjà 200 par DNS public. Le domaine
avait été interrogé avant sa création ; le routeur de mabzawork (192.168.1.1)
gardait la réponse NXDOMAIN pendant le TTL négatif de la zone (1 800 s).

## Contexte

Le déployeur s'arrête au premier environnement en échec : la Console Vocostar
n'a pas été déployée et l'ancienne route API avait déjà été retirée par Wrangler.
Une relance manuelle (suppression de `state/main.failed`) a suffi 15 minutes plus tard.

## Action proposée

Faire résoudre le contrôle de fumée par un DNS public (`curl --doh-url
https://cloudflare-dns.com/dns-query`), ou allonger l'attente quand le nom
d'hôte vient de changer.

## Critère de vérification

Un changement de `API_HOST` déployé juste après une requête sur le nouveau nom
passe le contrôle de fumée du premier coup.

## Suite

Intégré le 4 décembre 2026 : `deploy/deploy-api.sh` résout le contrôle de fumée
par `--doh-url https://cloudflare-dns.com/dns-query`.
