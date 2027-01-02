// JSON-LD builders. The types are the ones the portal specification names for each page kind:
// SoftwareApplication + ProgrammingLanguage on the home page, HowTo + SoftwareSourceCode on recipes and
// runbooks, TechArticle on diagnostics and articles, WebPage (with CollectionPage) on the rest.
import { REPO_TREE, VERSION, absolute } from './site.mjs';

const CTX = 'https://schema.org';

export function jsonLdScript(data) {
  // `<` is escaped so the document can never close the script element early; the result is still JSON.
  return JSON.stringify(data).replace(/</g, '\\u003c');
}

export function homeJsonLd({ description }) {
  return [
    {
      '@context': CTX,
      '@type': 'SoftwareApplication',
      name: 'Caiman',
      applicationCategory: 'DeveloperApplication',
      operatingSystem: 'macOS, Linux',
      softwareVersion: VERSION,
      isAccessibleForFree: true,
      description,
      url: absolute('/'),
    },
    {
      '@context': CTX,
      '@type': 'ProgrammingLanguage',
      name: 'Caiman',
      description,
      url: absolute('/'),
    },
  ];
}

export function pageJsonLd({ path, title, description }) {
  return [
    {
      '@context': CTX,
      '@type': 'WebPage',
      name: title,
      description,
      url: absolute(path),
      inLanguage: 'en',
    },
  ];
}

export function listingJsonLd({ path, title, description, items }) {
  return [
    {
      '@context': CTX,
      '@type': ['WebPage', 'CollectionPage'],
      name: title,
      description,
      url: absolute(path),
      inLanguage: 'en',
      mainEntity: {
        '@type': 'ItemList',
        numberOfItems: items.length,
        itemListElement: items.slice(0, 200).map((item, position) => ({
          '@type': 'ListItem',
          position: position + 1,
          name: item.title,
          url: absolute(item.path),
        })),
      },
    },
  ];
}

export function howToJsonLd({ path, title, goal, steps, source, sourceName }) {
  return [
    {
      '@context': CTX,
      '@type': 'HowTo',
      name: title,
      description: goal,
      url: absolute(path),
      inLanguage: 'en',
      step: steps.map((text, position) => ({
        '@type': 'HowToStep',
        position: position + 1,
        text,
      })),
    },
    {
      '@context': CTX,
      '@type': 'SoftwareSourceCode',
      name: sourceName,
      programmingLanguage: 'Caiman',
      text: source,
      url: absolute(path),
      codeRepository: REPO_TREE,
    },
  ];
}

export function techArticleJsonLd({ path, title, description }) {
  return [
    {
      '@context': CTX,
      '@type': 'TechArticle',
      headline: title,
      description,
      url: absolute(path),
      inLanguage: 'en',
    },
  ];
}
