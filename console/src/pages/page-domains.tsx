/** The organisation's own host names for a status page: DNS records to create, state, removal. */
import { Banner, Button, Input } from "@cloudflare/kumo";
import { PlusIcon, WarningIcon } from "@phosphor-icons/react";
import { useState } from "react";
import { ApiError, post, remove } from "../api.ts";
import { useResource } from "../data.ts";
import { t } from "../i18n.ts";
import { useCan } from "../session.ts";
import { useAction } from "../toast.ts";
import { Card, ConfirmDialog, CopyValue, DetailList, FormDialog, Read, StatusBadge, fieldError } from "../ui.tsx";

interface DomainRecord {
  type: "TXT" | "CNAME";
  name: string;
  value: string;
}

interface Domain {
  id: number;
  hostname: string;
  status: "pending" | "active";
  problem: "record_missing" | "dns_unavailable" | "hostname_taken" | null;
  cname_ok: boolean | null;
  records: DomainRecord[];
}

interface DomainList {
  /** Null when this instance does not offer custom domains. */
  target: string | null;
  items: Domain[];
}

const refusal = (error: unknown): string | undefined => {
  const code = error instanceof ApiError ? error.fields.find((field) => field.field === "hostname")?.code : undefined;
  switch (code) {
    case undefined:
      return undefined;
    case "duplicate":
      return t("Votre organisation utilise déjà ce domaine.", "Your organisation already uses this domain.");
    case "reserved":
      return t("Ce domaine est celui du serveur.", "This domain belongs to the server.");
    case "limit_reached":
      return t("Cette page a atteint le nombre maximal de domaines.", "This page has reached the maximum number of domains.");
    default:
      return t("Saisissez un nom de domaine complet, comme status.example.com, sans https:// ni chemin.", "Type a full domain name, such as status.example.com, without https:// or a path.");
  }
};

function situation(domain: Domain, published: boolean): string | undefined {
  if (domain.status === "active") {
    if (domain.problem === "record_missing") return t("L’enregistrement TXT a disparu. Rétablissez-le, sinon le domaine sera libéré après 48 heures.", "The TXT record is gone. Put it back, or the domain will be released after 48 hours.");
    if (!published) return t("Le domaine répondra quand la page sera publiée.", "The domain will answer once the page is published.");
    if (domain.cname_ok === false) return t("Le CNAME n’est pas visible. C’est normal si votre fournisseur DNS le masque ou l’aplatit.", "The CNAME is not visible. This is normal if your DNS provider proxies or flattens it.");
    return undefined;
  }
  switch (domain.problem) {
    case "record_missing":
      return t("L’enregistrement TXT n’est pas encore visible. Un changement DNS peut prendre plusieurs heures.", "The TXT record is not visible yet. A DNS change can take several hours.");
    case "dns_unavailable":
      return t("Le DNS de ce domaine ne répond pas. Nous réessayons.", "This domain’s DNS does not answer. We are trying again.");
    case "hostname_taken":
      return t("Une autre organisation utilise encore ce domaine. Retirez son enregistrement TXT : il sera libéré 48 heures après.", "Another organisation still uses this domain. Remove its TXT record: the domain is released 48 hours later.");
    default:
      return t("Créez ces deux enregistrements chez votre fournisseur DNS.", "Create these two records at your DNS provider.");
  }
}

export function PageDomains({ pageId, published }: { pageId: number; published: boolean }) {
  const path = `/api/v1/pages/${pageId}/domains`;
  const canManage = useCan("manage_pages");
  const domains = useResource<DomainList>(path, 30_000);
  const [adding, setAdding] = useState(false);
  if (domains.data?.target === null) return null;
  return (
    <Card
      title={t("Domaines personnalisés", "Custom domains")}
      text={t("Servez cette page sur votre propre nom de domaine. Activer ou retirer un domaine efface les abonnements aux notifications du navigateur.", "Serve this page on your own domain name. Activating or removing a domain deletes browser notification subscriptions.")}
      control={canManage && <Button size="sm" variant="secondary" icon={PlusIcon} onClick={() => setAdding(true)}>{t("Ajouter un domaine", "Add a domain")}</Button>}
      bodyClassName="p-0"
      className="max-w-[760px]"
    >
      <Read resource={domains} what={t("les domaines", "the domains")} rows={1}>
        {({ items }) =>
          items.length === 0 ? (
            <p className="m-0 p-5 text-sm text-kumo-subtle">{t("Aucun domaine.", "No domain.")}</p>
          ) : (
            items.map((domain) => <DomainRow key={domain.id} path={path} domain={domain} published={published} canManage={canManage} reload={domains.reload} />)
          )
        }
      </Read>
      {adding && <AddDomain path={path} close={() => setAdding(false)} reload={domains.reload} />}
    </Card>
  );
}

function DomainRow({ path, domain, published, canManage, reload }: { path: string; domain: Domain; published: boolean; canManage: boolean; reload: () => void }) {
  const [busy, run] = useAction();
  const [removing, setRemoving] = useState(false);
  const active = domain.status === "active";
  const text = situation(domain, published);

  const check = async () => {
    if (await run(() => post(`${path}/${domain.id}/check`))) reload();
  };
  const erase = async () => {
    if (await run(() => remove(`${path}/${domain.id}`), t("Domaine retiré", "Domain removed"))) reload();
  };

  return (
    <div className="flex flex-col gap-4 border-t border-kumo-hairline p-5 first:border-t-0">
      <div className="flex flex-wrap items-center gap-3">
        <span className="donnee min-w-0 flex-1 basis-52 break-all">
          {active && published ? <a className="text-kumo-link" href={`https://${domain.hostname}/`} target="_blank" rel="noopener noreferrer">{domain.hostname}</a> : domain.hostname}
        </span>
        <StatusBadge tone={active ? "success" : "warning"}>{active ? t("Actif", "Active") : t("En attente", "Pending")}</StatusBadge>
        {canManage && (
          <>
            <Button size="sm" variant="secondary" disabled={busy} aria-label={t(`Vérifier ${domain.hostname}`, `Check ${domain.hostname}`)} onClick={() => void check()}>{t("Vérifier", "Check")}</Button>
            <Button size="sm" variant="ghost" disabled={busy} aria-label={t(`Retirer ${domain.hostname}`, `Remove ${domain.hostname}`)} onClick={() => setRemoving(true)}>{t("Retirer", "Remove")}</Button>
          </>
        )}
      </div>
      {text && (active && domain.problem === "record_missing" ? <Banner variant="alert" size="sm" icon={<WarningIcon size={16} weight="fill" />} description={text} /> : <p className="m-0 text-sm text-kumo-subtle">{text}</p>)}
      {(!active || domain.problem === "record_missing") &&
        domain.records.map((record) => (
          <DetailList
            key={record.type}
            rows={[
              { label: "Type", value: record.type },
              { label: t("Nom", "Name"), value: <CopyValue value={record.name} /> },
              { label: t("Valeur", "Value"), value: <CopyValue value={record.value} /> },
            ]}
          />
        ))}
      <ConfirmDialog
        open={removing}
        close={() => setRemoving(false)}
        danger
        title={t(`Retirer « ${domain.hostname} » ?`, `Remove “${domain.hostname}”?`)}
        action={t("Retirer le domaine", "Remove the domain")}
        onConfirm={() => void erase()}
        text={t("La page cesse aussitôt de répondre sur ce domaine. Les visiteurs devront se réabonner aux notifications du navigateur. Supprimez ensuite les enregistrements DNS.", "The page stops answering on this domain at once. Visitors will need to subscribe again for browser notifications. Then delete its DNS records.")}
      />
    </div>
  );
}

function AddDomain({ path, close, reload }: { path: string; close: () => void; reload: () => void }) {
  const [busy, run] = useAction();
  const [hostname, setHostname] = useState("");
  const [error, setError] = useState<string>();

  const submit = async () => {
    setError(undefined);
    const done = await run(() => post(path, { hostname }), t("Domaine ajouté", "Domain added"), (refused) => setError(refusal(refused)));
    if (done) reload();
    return done;
  };

  return (
    <FormDialog
      open
      close={close}
      title={t("Ajouter un domaine", "Add a domain")}
      text={t("Vous créerez ensuite deux enregistrements DNS : l’un prouve que le domaine est à vous, l’autre y amène vos visiteurs. Une fois le domaine actif, les visiteurs devront se réabonner aux notifications du navigateur.", "You will then create two DNS records: one proves that the domain is yours, the other brings your visitors. Once the domain is active, visitors will need to subscribe again for browser notifications.")}
      action={t("Ajouter", "Add")}
      busy={busy}
      submit={submit}
    >
      <Input label={t("Nom de domaine", "Domain name")} className="font-mono" placeholder="status.example.com" autoComplete="off" spellCheck={false} value={hostname} onChange={(event) => setHostname(event.target.value)} {...fieldError(error)} />
    </FormDialog>
  );
}
