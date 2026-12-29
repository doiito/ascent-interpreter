import { defineConfig } from "vitepress";
import { withMermaid } from "vitepress-plugin-mermaid";

export default withMermaid(
  defineConfig({
    base: "/ascent-interpreter/",
    title: "Ascent Interpreter",
    description: "Interpreter for Ascent Datalog programs",
    themeConfig: {
      nav: [
        { text: "Guide", link: "/guide/getting-started" },
        { text: "Reference", link: "/reference/syntax" },
      ],
      sidebar: [
        {
          text: "Guide",
          items: [
            { text: "Getting Started", link: "/guide/getting-started" },
            { text: "Writing Programs", link: "/guide/writing-programs" },
            { text: "Embedding", link: "/guide/embedding" },
          ],
        },
        {
          text: "Reference",
          items: [
            { text: "Syntax", link: "/reference/syntax" },
            { text: "Types & Aggregators", link: "/reference/types" },
            { text: "Architecture", link: "/reference/architecture" },
            { text: "Compatibility", link: "/requirements/ascent-compatibility" },
            { text: "Requirements", link: "/requirements/requirements" },
            { text: "Optimization design", link: "/requirements/optimization" },
            { text: "Incremental evaluation", link: "/requirements/incremental-optimization" },
            { text: "Runtime extensions", link: "/requirements/extension-design" },
            { text: "External review", link: "/requirements/review" },
            { text: "Validation history", link: "/requirements/history" },
            { text: "GitHub Releases", link: "/requirements/release-automation" },
            { text: "Release checks", link: "/requirements/release" },
          ],
        },
      ],
      socialLinks: [
        {
          icon: "github",
          link: "https://github.com/doiito/ascent-interpreter",
        },
      ],
    },
  }),
);
