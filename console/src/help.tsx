/** The two help windows: the words of the tool and its keyboard shortcuts. */
import { t } from "./i18n.ts";
import { FormDialog, Kbd } from "./ui.tsx";

const words = (): [string, string][] => [
  [t("Moniteur", "Monitor"), t("Une vérification répétée : un site répond, une machine est joignable, un certificat n’expire pas bientôt.", "A repeated check: a site answers, a machine is reachable, a certificate does not expire soon.")],
  [t("Collecteur", "Collector"), t("La machine qui fait les vérifications. Le serveur en a déjà un. Ajoutez-en un ailleurs pour surveiller un réseau privé.", "The machine that runs the checks. The server has one built in. Add another elsewhere to watch a private network.")],
  ["Notification", t("Le message envoyé à votre équipe quand un moniteur tombe en panne, puis quand il revient.", "The message sent to your team when a monitor goes down, then when it comes back.")],
  [t("Page de statut", "Status page"), t("La page que vous montrez à vos utilisateurs. Vous choisissez ce qui y figure, et sous quel nom.", "The page you show your users. You choose what is on it, and under which name.")],
  ["Incident", t("Ce que vous écrivez sur la page de statut pour expliquer une panne et son avancement.", "What you write on the status page to explain an outage and its progress.")],
];

export function FirstSteps({ open, close }: { open: boolean; close: () => void }) {
  return (
    <FormDialog open={open} close={close} title={t("Comprendre Status Page", "How Status Page works")} text={t("Cinq mots suffisent.", "Five words are enough.")}>
      <dl className="m-0 flex flex-col gap-4 text-base">
        {words().map(([word, meaning]) => (
          <div key={word}>
            <dt className="font-medium text-kumo-default">{word}</dt>
            <dd className="m-0 mt-0.5 text-pretty text-kumo-subtle">{meaning}</dd>
          </div>
        ))}
      </dl>
    </FormDialog>
  );
}

export function Shortcuts({ open, close }: { open: boolean; close: () => void }) {
  const shortcuts: [string, string[]][] = [
    [t("Recherche rapide", "Quick search"), ["⌘", "K"]],
    [t("Réduire ou ouvrir le menu", "Collapse or open the menu"), ["⌘", "B"]],
    [t("Fermer une fenêtre", "Close a window"), [t("Échap", "Esc")]],
  ];
  return (
    <FormDialog open={open} close={close} title={t("Raccourcis clavier", "Keyboard shortcuts")} text={t("Sous Windows et Linux, Ctrl remplace ⌘.", "On Windows and Linux, Ctrl replaces ⌘.")}>
      <ul className="m-0 list-none p-0 text-base">
        {shortcuts.map(([what, keys]) => (
          <li key={what} className="flex items-center justify-between gap-4 border-t border-kumo-hairline py-2.5 first:border-t-0">
            {what}
            <span className="flex gap-1">{keys.map((key) => <Kbd key={key}>{key}</Kbd>)}</span>
          </li>
        ))}
      </ul>
    </FormDialog>
  );
}
