export const extensionCatalog = [
  {
    id: "bitwarden",
    name: "Bitwarden",
    firefox: "bitwarden-password-manager",
    chromium: "nngceckbapebfimnlniiiahkandclblb",
  },
  {
    id: "darkReader",
    name: "Dark Reader",
    firefox: "darkreader",
    chromium: "eimadpbcbfnmbkopoojfekhnkhdbieeh",
  },
  {
    id: "languageTool",
    name: "LanguageTool",
    firefox: "languagetool",
    chromium: "oldceeleldhonbafppcapldpdifcinji",
  },
  {
    id: "singleFile",
    name: "SingleFile",
    firefox: "single-file",
    chromium: "mpiodijhokgodhhofbcjdecpffjipkle",
  },
] as const;

export type CatalogExtension = (typeof extensionCatalog)[number];

export function extensionStoreUrl(
  entry: CatalogExtension,
  browser: string,
): string | null {
  if (browser === "firefox")
    return `https://addons.mozilla.org/firefox/addon/${entry.firefox}/`;
  switch (browser) {
    case "chromium":
    case "chrome":
    case "edge":
    case "brave":
    case "yandex":
    case "vivaldi":
      return `https://chromewebstore.google.com/detail/${entry.chromium}`;
    default:
      return null;
  }
}
