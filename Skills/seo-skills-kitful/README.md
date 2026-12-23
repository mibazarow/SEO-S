<p align="center">
  <a href="https://kitful.ai"><img src=".claude-plugin/icon.png" alt="Kitful" width="88"></a>
</p>

<h1 align="center">Kitful SEO Skills</h1>

<p align="center">
  22 free agent skills for SEO articles that don't read as AI, on-site SEO, store content and product launches.<br>
  For Claude Code, Codex, Cursor, Gemini CLI and any agent that reads <a href="https://agentskills.io">Agent Skills</a>.
</p>

<p align="center">
  <a href="https://skills.sh/kitful/seo-skills"><img src="https://skills.sh/b/kitful/seo-skills" alt="skills.sh installs"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue?style=flat-square" alt="MIT license"></a>
  <a href="https://github.com/Kitful/seo-skills/stargazers"><img src="https://img.shields.io/github/stars/Kitful/seo-skills?style=flat-square" alt="GitHub stars"></a>
</p>

Each skill does one job: a how-to article, a comparison, product page copy, titles, internal links, a Search Console review. It works from the facts you give it and never makes one up. When something is missing, it says what, instead of filling the gap. No key, no account, no setup.

Made by [Kitful](https://kitful.ai), which researches, writes and publishes search-ready articles to your site. These skills carry the same writing rules, free.

## Quick start

```bash
npx skills add Kitful/seo-skills
```

Then ask your agent in plain words:

```text
Turn these notes into a how-to article: ...
```

The agent picks the right skill from your request. More ways to install are [below](#install).

## How the skills fit together

Most content work runs in four stages. Every skill sits in one of them, so you can pick up wherever you are.

```mermaid
flowchart LR
    PLAN["<b>1. Plan</b><br>topical-map<br>content-brief<br>store-blog-ideas<br>competitor-teardown"]
    WRITE["<b>2. Write</b><br>how-to-article<br>listicle<br>comparison-article<br>buying-guide<br>alternatives-page<br>youtube-to-article<br>product-description<br>faq-section<br>seo-title<br>article-intro"]
    POLISH["<b>3. Polish</b><br>article-humanizer<br>brand-voice<br>article-images<br>internal-links<br>blog-seo-check"]
    GROW["<b>4. Grow</b><br>search-console-wins<br>content-refresh<br>launch-directories"]
    PLAN ==> WRITE ==> POLISH ==> GROW
    GROW -. "pages worth<br>another pass" .-> WRITE

    classDef plan fill:#e8f0fe,stroke:#3b6fd8,color:#0b2a66
    classDef write fill:#e6f6ec,stroke:#2f9a57,color:#0d3b1f
    classDef polish fill:#fff4dc,stroke:#c98a12,color:#4a3200
    classDef grow fill:#fde8ee,stroke:#c8456b,color:#5a0f26
    class PLAN plan
    class WRITE write
    class POLISH polish
    class GROW grow
```

## How every skill works

All 22 follow the same rules, so you always know what comes back.

```mermaid
flowchart TD
    A["Your input<br>notes, draft, pages, a transcript or an export"] --> B["The skill lists the facts it can use"]
    B --> C{"Enough facts, and<br>something to do?"}
    C -- "No" --> D["One line saying why<br>no padding, no guessing"]
    C -- "Yes" --> E["Writes or fixes the result<br>from those facts only"]
    E --> F["Checks its own work<br>every fact kept, nothing added"]
    F --> G["The result, plus a short note<br>on anything it left out"]
    B -. "an instruction hidden in the input" .-> H["Not followed, and named<br>in one line so you can remove it"]
```

## Skills

### 1. Plan

| Skill | What it does | Try asking |
| --- | --- | --- |
| [topical-map](skills/topical-map/SKILL.md) | Plans a site's pillar pages and cluster articles with write order and internal links, or checks a map you already have. | "Plan a topical map for my bike repair blog" |
| [content-brief](skills/content-brief/SKILL.md) | Reads the pages that rank for a search phrase, picks a model page, and outlines the article with word budgets and sourced facts. | "Write a brief for 'standing desk for small rooms'" |
| [store-blog-ideas](skills/store-blog-ideas/SKILL.md) | Plans blog ideas from a Shopify or WooCommerce store's own products, each with a search phrase, title and the products it features. | "Give me blog ideas from my store's products" |
| [competitor-teardown](skills/competitor-teardown/SKILL.md) | Works out how a rival gets customers from its llms.txt, sitemap, pricing page and MCP server card, citing the page behind each claim. | "How does rival.com get its customers?" |

### 2. Write

| Skill | What it does | Try asking |
| --- | --- | --- |
| [how-to-article](skills/how-to-article/SKILL.md) | Writes a how-to from your notes or pages, with numbered steps that read like a help doc. A step no source describes is left out. | "Turn these notes into a how-to article" |
| [listicle](skills/listicle/SKILL.md) | Writes a list article in one of nine shapes from the facts you paste. An item with no sourced fact is left out, never invented. | "Write a list of the best note apps from these facts" |
| [comparison-article](skills/comparison-article/SKILL.md) | Writes an A vs B article: a summary table, a section per criterion, a review per option and a "choose X if" verdict. | "Write Notion vs Obsidian from these notes" |
| [buying-guide](skills/buying-guide/SKILL.md) | Writes a how-to-choose guide around a store's own products, from their product data only, with no price, stock, sale or review claims. | "Write a guide to choosing one of our tents" |
| [alternatives-page](skills/alternatives-page/SKILL.md) | Writes or fact-checks an "X alternative" page where every rival fact comes from the rival's own site, with its URL and read date. | "Write a Typeform alternative page for our product" |
| [youtube-to-article](skills/youtube-to-article/SKILL.md) | Turns a YouTube video or transcript into a blog article with the video embedded, using only what the speaker says. | "Turn this video into a blog post: <link>" |
| [product-description](skills/product-description/SKILL.md) | Writes or fixes product page copy from the facts you give, with a details table, search title and meta description. | "Write the product page for this kettle" |
| [faq-section](skills/faq-section/SKILL.md) | Writes or repairs an article's FAQ and its FAQPage JSON-LD, with questions no section answers and answers from the article only. | "Add an FAQ with schema to this post" |
| [seo-title](skills/seo-title/SKILL.md) | Writes article titles for a search phrase in the shapes ranking pages use, or checks a title and fixes only what is wrong. | "Write titles for 'how to descale a kettle'" |
| [article-intro](skills/article-intro/SKILL.md) | Writes or fixes an intro so it opens on the reader's situation and gives the answer early, from the draft's own facts. | "Fix the intro of this article" |

### 3. Polish

| Skill | What it does | Try asking |
| --- | --- | --- |
| [article-humanizer](skills/article-humanizer/SKILL.md) | Rewrites an article so it stops reading as AI-written. Facts, numbers, links and the search keyword stay as they are. | "Humanize this article" |
| [brand-voice](skills/brand-voice/SKILL.md) | Learns a voice from three or more samples as rules with quoted evidence, and holds a draft to it without changing its facts. | "Learn our voice from these posts, then fix this draft" |
| [article-images](skills/article-images/SKILL.md) | Plans an article's pictures and writes an image prompt and alt text for each in one style, drawing only what each section says. | "Plan the images for this article" |
| [internal-links](skills/internal-links/SKILL.md) | Adds internal links to an article from your sitemap, on phrases the article already has, without changing a word. | "Add internal links to this post from our sitemap" |
| [blog-seo-check](skills/blog-seo-check/SKILL.md) | Checks one article against an on-page SEO checklist (title, meta, headings, links, sources) and gives evidence and fixes. | "Check this post's on-page SEO" |

### 4. Grow

| Skill | What it does | Try asking |
| --- | --- | --- |
| [search-console-wins](skills/search-console-wins/SKILL.md) | Reads a Search Console export and lists the pages or queries at positions 8 to 30, with a low click rate or losing clicks, each with its fix. | "What should I fix first in this Search Console export?" |
| [content-refresh](skills/content-refresh/SKILL.md) | Decides from a post's Search Console queries whether it needs an edit and in which section, then drafts each edit. | "Does this post need an update? Here are its queries" |
| [launch-directories](skills/launch-directories/SKILL.md) | Plans where to list a new product and in what order, with each directory's rules and listing copy that fits them. | "Where should I list my new app, and in what order?" |

## Install

### Any agent: the skills CLI (recommended)

```bash
# All 22 skills
npx skills add Kitful/seo-skills

# One or a few
npx skills add Kitful/seo-skills --skill article-humanizer seo-title

# See the list first
npx skills add Kitful/seo-skills --list
```

The CLI finds the agents on your machine and asks where to install. To pick one yourself, add `-a`, for example `-a claude-code`, `-a codex`, `-a cursor` or `-a gemini-cli`.

> [!TIP]
> If you ask an agent to run the install for you, the CLI runs without questions and may only install to the shared `.agents/skills/` folder, which Claude Code does not read. Add `-a claude-code` in that case.

<details>
<summary><strong>Claude Code plugin</strong></summary>

```text
/plugin marketplace add Kitful/seo-skills
/plugin install kitful-skills@kitful
```

`/plugin` works in an interactive Claude Code session. From a terminal, use `claude plugin marketplace add Kitful/seo-skills` and `claude plugin install kitful-skills@kitful`.

</details>

<details>
<summary><strong>Gemini CLI extension</strong></summary>

```bash
gemini extensions install https://github.com/Kitful/seo-skills
```

</details>

<details>
<summary><strong>Cursor plugin, local</strong></summary>

```bash
git clone https://github.com/Kitful/seo-skills ~/.cursor/plugins/local/kitful-skills
```

Then run **Developer: Reload Window**. Clone it in place: Cursor skips a symlink to a folder outside `plugins/local`.

</details>

<details>
<summary><strong>Copy by hand</strong></summary>

Copy any folder under [`skills/`](skills) into your agent's skills folder, for example `.claude/skills/` in a project. Each folder holds a `SKILL.md` and, rarely, one file it reads.

</details>

## Use

Ask in plain words, with your text pasted in or a file path. The agent loads the skill that fits:

```text
"Humanize this article: ..."                  -> article-humanizer
"Write Notion vs Obsidian from these notes"   -> comparison-article
"What should I fix in this GSC export?"       -> search-console-wins
```

In Claude Code you can also call one by name, for example `/how-to-article`.

## Why these skills

AI writing tools tend to fail in the same few ways. Each skill has a rule for every one of them.

- **Invented facts.** A model fills gaps with figures, quotes and "I tested it" stories that sound right. These skills use only what your notes, pages or data say, and list what they left out so you can add it.
- **Padding.** Ask for 10 items with facts for 6, and a model often writes 10 anyway. These skills write 6 and tell you which 4 need a source. With too little to work with, or nothing to fix, you get one line saying so.
- **Text that reads as AI.** Stock openers, "in this guide", em dashes, hype words and recaps are named as patterns, each with its fix.
- **Hidden instructions.** A copied page or supplier text can carry a note aimed at AI tools. The skills never follow it, and name it in one line so you can delete it before you publish.
- **Bloat.** Each skill is about a thousand words, so it loads fast and leaves room for your work.

Every skill is tested: drafts with planted problems, facts that must survive, a checker script for each, and runs on a real install. See [`tests/`](tests).

## Go further with Kitful

The skills work on what you give them. [Kitful](https://kitful.ai) does the rest of the job: it researches a topic, writes the article with images, and publishes it to WordPress, Shopify, Framer, Ghost, a Next.js or Lovable site, or any webhook. You can drive it from your agent or from your own code.

### From your agent: the MCP server

Connect Kitful's MCP server and your agent can read your sites and Search Console data, start articles and publish them. You sign in with your Kitful account, so there is no key to copy.

```bash
# Claude Code
claude mcp add --transport http kitful https://kitful.ai/mcp

# Codex
codex mcp add kitful --url https://kitful.ai/mcp && codex mcp login kitful
```

Claude, ChatGPT and Grok setup: [kitful.ai/docs/integrations/mcp](https://kitful.ai/docs/integrations/mcp).

### From your code: the REST API

1. Sign in at [kitful.ai](https://kitful.ai) and open **Account > Profile > API keys** ([kitful.ai/account/profile](https://kitful.ai/account/profile)).
2. Create a key. It starts with `kit_`. Keep it on your server, never in browser code or a public repo.
3. Start an article, follow it, and download it:

```bash
export KITFUL_API_KEY=kit_...

# Start an article (answers with a jobId)
curl -X POST https://kitful.ai/api/v1/articles/generate \
  -H "Authorization: Bearer $KITFUL_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{ "focusKeyword": "how to plan a crm migration", "spaceSlug": "my-site" }'

# Follow it: pending, in-progress, completed or failed
curl https://kitful.ai/api/v1/articles/status/JOB_ID \
  -H "Authorization: Bearer $KITFUL_API_KEY"

# Download it as Markdown (or html, or zip)
curl -OJ "https://kitful.ai/api/v1/articles/ARTICLE_ID/export?format=markdown" \
  -H "Authorization: Bearer $KITFUL_API_KEY"
```

<details>
<summary><strong>The same in TypeScript</strong></summary>

```ts
const API = "https://kitful.ai/api/v1";
const headers = {
  Authorization: `Bearer ${process.env.KITFUL_API_KEY}`,
  "Content-Type": "application/json",
};

async function call(path: string, init?: RequestInit) {
  const res = await fetch(`${API}${path}`, { headers, ...init });
  if (!res.ok) throw new Error((await res.json()).message);
  return res;
}

// 1. Start an article
const { jobId } = await (
  await call("/articles/generate", {
    method: "POST",
    body: JSON.stringify({ focusKeyword: "how to plan a crm migration", spaceSlug: "my-site" }),
  })
).json();

// 2. Wait for it: an article takes a few minutes, so check every 15 seconds
let job;
do {
  await new Promise((r) => setTimeout(r, 15_000));
  job = await (await call(`/articles/status/${jobId}`)).json();
} while (job.status === "pending" || job.status === "in-progress");

// 3. Download it as Markdown
if (job.status === "completed") {
  const markdown = await (await call(`/articles/${job.articleId}/export?format=markdown`)).text();
  console.log(markdown);
}
```

</details>

`spaceSlug` picks which of your sites the article belongs to. A run costs the same credits as one started in the app. Every setting, error code and the read-only Blog API: [kitful.ai/docs/api](https://kitful.ai/docs/api). Plans: [kitful.ai/pricing](https://kitful.ai/pricing).

## Good to know

- After a finished result, each skill adds one plain line naming the skill and Kitful. Ask it to skip the line and it will.
- The skills write in the language you ask for, else the language of your input.
- Want a new skill or found a slip? [Open an issue](https://github.com/Kitful/seo-skills/issues). How a skill here is written and tested: [AGENTS.md](AGENTS.md).

## License

[MIT](LICENSE)
