import type { ToolName } from "@/lib/analytics"

type ToolContent = {
  heading: string
  intro: string
  steps: readonly string[]
  handles: readonly string[]
  example: string
  faqs: readonly { question: string; answer: string }[]
  guide: string
  related: readonly ToolName[]
}

export const TOOL_CONTENT: Record<ToolName, ToolContent> = {
  compare: {
    heading: "How to compare .env files",
    intro:
      "Use the ENV comparison tool to find configuration drift before a deployment. It compares keys and values across two or more dotenv files while keeping values hidden by default.",
    steps: [
      "Paste or load each .env file into a separate environment card.",
      "Review variables that are missing, different, or identical across every file.",
      "Copy the missing assignments for a specific environment, then review their values before use.",
    ],
    handles: [
      "Two or more development, staging, production, or .env.example files",
      "Missing variables and variables with different values",
      "Comments, blank lines, quoted values, and shell-style export prefixes",
      "Duplicate and malformed assignments reported by the shared ENV parser",
    ],
    example:
      ".env.example\nAPI_URL=\nLOG_LEVEL=\n\n.env.production\nAPI_URL=https://api.example.com\n\nResult: LOG_LEVEL is missing from production",
    faqs: [
      {
        question: "Are ENV values uploaded for comparison?",
        answer:
          "No. Files are read with the browser File API and compared in this tab. EnvSift does not send their contents, keys, values, or filenames to a server or analytics service.",
      },
      {
        question: "Can I compare more than two .env files?",
        answer:
          "Yes. Add as many environment cards as needed. The result shows missing keys per file and value differences across every complete row.",
      },
      {
        question: "Does EnvSift expose secret values in the result?",
        answer:
          "Values remain masked until you choose Reveal values. Missing-key exports should still be reviewed before they are copied into another environment.",
      },
    ],
    guide: "compare-env-and-env-example",
    related: ["inspect", "example", "merge"],
  },
  inspect: {
    heading: "How to validate an .env file",
    intro:
      "The ENV validator checks portable dotenv syntax and common configuration mistakes before the file reaches an application or CI pipeline.",
    steps: [
      "Paste or load the ENV file you want to validate.",
      "Fix syntax errors first, because malformed assignments cannot be interpreted safely.",
      "Review warnings for duplicate keys, empty values, unresolved references, and whitespace that runtimes may handle differently.",
    ],
    handles: [
      "Invalid or non-portable variable names",
      "Lines without a valid key-value assignment",
      "Duplicate keys and empty values",
      "References such as ${HOST} when HOST is not defined in the same file",
      "Leading or trailing whitespace that can change a value",
    ],
    example:
      "API URL=https://example.com\nPORT=3000\nPORT=4000\nTOKEN=\nAPI_URL=${HOST}/v1\n\nResult: invalid key, duplicate PORT, empty TOKEN, and missing HOST",
    faqs: [
      {
        question: "What does the ENV validator consider an error?",
        answer:
          "An error is a line EnvSift cannot safely parse as a portable key-value assignment. Warnings are valid assignments that may still cause unexpected behavior.",
      },
      {
        question: "Does validation prove that credentials work?",
        answer:
          "No. EnvSift validates file structure and references. It cannot connect to databases, APIs, or deployment platforms to verify a credential.",
      },
      {
        question: "Can I validate an .env.example file?",
        answer:
          "Yes. Empty values are expected in many templates, so review those warnings in context and focus on malformed or duplicate keys.",
      },
    ],
    guide: "validate-env-before-deployment",
    related: ["format", "compare", "example"],
  },
  format: {
    heading: "How to format a dotenv file",
    intro:
      "Normalize a dotenv file so configuration changes are easier to review. Choose a quote policy, preserve or remove comments, and sort variables without uploading the file.",
    steps: [
      "Paste or load the unformatted ENV file.",
      "Choose smart, always, or never quoting and decide whether to keep comments and order.",
      "Review the formatted result, then copy or download it as a new file.",
    ],
    handles: [
      "Consistent quoting for spaces and special characters",
      "Alphabetical ordering or original assignment order",
      "Comment preservation or removal",
      "Duplicate keys collapsed to their last valid assignment",
      "Unsafe unquoted values rejected instead of silently changed",
    ],
    example:
      'Before\nPORT = 3000\nAPP_NAME=My App\nPORT=4000\n\nAfter\nAPP_NAME="My App"\nPORT=4000',
    faqs: [
      {
        question: "Will formatting change ENV values?",
        answer:
          "Smart quoting preserves parsed values while normalizing their representation. The no-quotes option refuses values that would become unsafe without quotes.",
      },
      {
        question: "Which duplicate assignment is kept?",
        answer:
          "EnvSift keeps the last valid assignment for a duplicate key, matching the precedence used by many dotenv loaders.",
      },
      {
        question: "Can comments stay in their original positions?",
        answer:
          "Yes, when original order is selected. With alphabetical sorting, comments are collected above the sorted assignments so they are not attached to the wrong key.",
      },
    ],
    guide: "format-dotenv-node-docker-shell",
    related: ["inspect", "convert", "merge"],
  },
  example: {
    heading: "How to create a safe .env.example",
    intro:
      "Generate a shareable inventory of required environment variables from a working .env file. Assignment values are removed locally, while comments can be preserved for setup guidance.",
    steps: [
      "Paste or load the source .env file.",
      "Preserve its comments and order, or sort and deduplicate the keys.",
      "Review comments for manually written secrets before committing the generated template.",
    ],
    handles: [
      "Removal of every parsed assignment value",
      "Optional comment and blank-line preservation",
      "Sorted, deduplicated output when preferred",
      "Invalid and duplicate lines marked or omitted instead of copied as secrets",
    ],
    example:
      "Source\nDATABASE_URL=postgres://user:pass@localhost/app\nPORT=3000\n\nTemplate\nDATABASE_URL=\nPORT=",
    faqs: [
      {
        question: "Is the generated .env.example automatically safe to commit?",
        answer:
          "Assignment values are removed, but comments are human-written and may contain sensitive text. Always review the output before committing it.",
      },
      {
        question: "Should optional variables be included?",
        answer:
          "Usually yes. Document optional variables with comments and safe example guidance so teammates know they exist without receiving real credentials.",
      },
      {
        question: "What happens to duplicate keys?",
        answer:
          "Preserved-order output marks later duplicates as omitted. Sorted output emits each valid key once.",
      },
    ],
    guide: "compare-env-and-env-example",
    related: ["inspect", "compare", "format"],
  },
  merge: {
    heading: "How to merge and clean .env files",
    intro:
      "Combine two dotenv files into one stable result. You control which file wins conflicting values or resolve each conflict manually.",
    steps: [
      "Load the lower- and higher-priority ENV files into File A and File B.",
      "Choose a winning file for all conflicts, or select manual resolution.",
      "Review conflicts and download the alphabetically sorted merged file.",
    ],
    handles: [
      "Keys present in only one source file",
      "Identical assignments collapsed into one line",
      "Different values resolved by explicit precedence",
      "Duplicates within each file removed before merging",
      "Malformed input rejected with the source file and line number",
    ],
    example:
      "File A\nPORT=3000\nLOG_LEVEL=debug\n\nFile B\nPORT=8080\nAPI_URL=https://api.example.com\n\nFile B wins\nAPI_URL=https://api.example.com\nLOG_LEVEL=debug\nPORT=8080",
    faqs: [
      {
        question: "Which file wins conflicts by default?",
        answer:
          "File B wins by default. Change the selector to File A or manual resolution before using the output.",
      },
      {
        question: "Does merging preserve comments?",
        answer:
          "No. Merge output is a clean, sorted set of assignments. Use the formatter when preserving comments is important.",
      },
      {
        question: "Can EnvSift merge more than two files at once?",
        answer:
          "The merge tool handles two files so precedence stays explicit. Merge the result with another file when a third layer is needed.",
      },
    ],
    guide: "prevent-environment-configuration-drift",
    related: ["compare", "format", "convert"],
  },
  convert: {
    heading: "How to convert environment variable formats",
    intro:
      "Move a flat configuration between dotenv, JSON, shell export, and Docker Compose syntax while keeping every value in the browser.",
    steps: [
      "Select ENV or flat JSON as the input format and paste or load the source.",
      "Choose ENV, JSON, shell exports, or Docker Compose for the output.",
      "For Compose, choose literal values or references to host environment variables.",
    ],
    handles: [
      "ENV and shell export input",
      "Flat JSON objects with string, number, boolean, or null values",
      "Normalized dotenv and formatted JSON output",
      "Shell export statements and Docker Compose environment blocks",
      "Unsafe JSON integers and nested values rejected to prevent data loss",
    ],
    example:
      'ENV input\nPORT=3000\nDEBUG=true\n\nJSON output\n{\n  "DEBUG": "true",\n  "PORT": "3000"\n}',
    faqs: [
      {
        question: "Does JSON conversion preserve value types?",
        answer:
          "ENV values are strings, so ENV-to-JSON output uses strings. JSON input values are converted to their string representation when targeting an ENV format.",
      },
      {
        question: "Are nested JSON objects supported?",
        answer:
          "No. Environment variables are flat key-value pairs, so nested objects and arrays are rejected instead of being flattened ambiguously.",
      },
      {
        question: "What is the difference between Docker value modes?",
        answer:
          "Literal mode writes the values into the Compose block. Reference mode writes expressions such as ${PORT} so Compose reads the host variable at runtime.",
      },
    ],
    guide: "format-dotenv-node-docker-shell",
    related: ["format", "merge", "inspect"],
  },
  score: {
    heading: "How the ENV hygiene score works",
    intro:
      "The score starts at 100 and loses points per finding, capped per category so one noisy problem cannot hide the rest. Each finding names the variable and the fix, never the value.",
    steps: [
      "Paste or load a .env file, and optionally the matching .env.example.",
      "Read the category breakdown and fix the highest-severity findings first.",
      "Share the PNG card or the README badge. Both contain the score, names, and counts only.",
    ],
    handles: [
      "Live provider keys and inline private keys in plain files",
      "Secrets behind public prefixes such as NEXT_PUBLIC_, VITE_, and EXPO_PUBLIC_",
      "Empty, short, and placeholder secrets like changeme",
      "Names missing from .env or .env.example",
      "Duplicates, invalid lines, unclosed quotes, unquoted spaces, and naming",
    ],
    example:
      "NEXT_PUBLIC_STRIPE_SECRET=...\nJWT_SECRET=changeme\nPORT=3000\nPORT=4000\n\nResult: public secret, weak secret, and a duplicate",
    faqs: [
      {
        question: "Is my .env file uploaded to calculate the score?",
        answer:
          "No. Scoring runs in this tab with the same open source rules the EnvSift CLI uses. Analytics only receive the grade and a coarse variable count.",
      },
      {
        question: "What does the share card contain?",
        answer:
          "The score, grade, category counts, and up to three finding titles with variable names. Values never reach the card, the badge, or the URL.",
      },
      {
        question: "Can I score a whole project instead of one file?",
        answer:
          "Yes. Run envsift report in the project to score every env file together with how the code uses each variable.",
      },
    ],
    guide: "validate-env-before-deployment",
    related: ["inspect", "example", "why"],
  },
  why: {
    heading: "How to debug an undefined environment variable",
    intro:
      "Most undefined variables come from a handful of causes: a missing client prefix, a file that is never loaded, a value baked in at build time, or a process that was never restarted. The troubleshooter checks them in that order for your stack.",
    steps: [
      "Pick your stack and, optionally, type the variable name.",
      "Answer where it is defined, where it is read, and when it is undefined.",
      "Apply the fix for the most likely cause, then work through the other checks.",
    ],
    handles: [
      "Next.js NEXT_PUBLIC_ and Vite VITE_ client exposure rules",
      "Load order for Next.js, Vite, dotenv, Docker Compose, and Vercel",
      "Build-time inlining versus runtime environment",
      "Compose .env interpolation versus container environment",
      "Restart, redeploy, and environment-scope mistakes",
    ],
    example:
      "Stack: Next.js\nVariable: API_URL\nRead in: browser code\n\nDiagnosis: rename to NEXT_PUBLIC_API_URL, then restart",
    faqs: [
      {
        question: "Is the variable name sent anywhere?",
        answer:
          "No. The diagnosis is computed in this tab. Analytics only receive the stack and the diagnosis category, never names or values.",
      },
      {
        question: "Can it look at my actual project?",
        answer:
          "The website only knows your answers. Run envsift why VAR in the project to see which files define it, which one wins, and where the code reads it.",
      },
      {
        question: "Why does it work locally but not in production?",
        answer:
          ".env files are usually gitignored, so they never reach the host, and client-side values are fixed at build time. Set the variable on the platform and rebuild.",
      },
    ],
    guide: "why-is-my-env-var-undefined",
    related: ["score", "compare", "inspect"],
  },
  send: {
    heading: "How to send an .env file securely",
    intro:
      "Encrypt environment variables in your browser to the SSH keys a teammate already publishes on GitHub. Only the holder of the matching private key can read the result.",
    steps: [
      "Paste or drop the .env file, or a single secret value.",
      "Add one or more GitHub usernames and compare the key fingerprints with your teammate if it matters.",
      "Encrypt, then share the link or the downloaded .envsift file over any channel.",
    ],
    handles: [
      "ssh-ed25519 and ssh-rsa keys from github.com/<user>.keys",
      "age X25519 identities published as an envsift.pub gist",
      "Several recipients in one encrypted payload",
      "Files that open with envsift open or the age CLI",
    ],
    example:
      "envsift.damnlabs.com/o#v1.eyJ2IjoxLCJ0byI6WyJvY3RvY2F0Il0...\n\nOpen it here, or run:\nenvsift open '<link>'",
    faqs: [
      {
        question: "Can EnvSift read what I send?",
        answer:
          "No. Encryption happens in this tab and the encrypted payload lives in the part of the link after #, which browsers never send to a server.",
      },
      {
        question: "What if the link leaks?",
        answer:
          "The link is encrypted to the recipient's SSH keys. Without one of their private keys it cannot be decrypted, but rotate the secrets if a private key leaks too.",
      },
      {
        question: "Which file format is used?",
        answer:
          "The payload is a standard age file. The .envsift file and link wrap it with a small header naming the recipients; the age bytes also decrypt with age -d -i ~/.ssh/id_ed25519.",
      },
    ],
    guide: "prevent-environment-configuration-drift",
    related: ["open", "request", "handover"],
  },
  open: {
    heading: "How to open an encrypted .env link",
    intro:
      "Decrypt an EnvSift link or file locally with the SSH or age key it was encrypted to. Your private key is read by this tab and never uploaded.",
    steps: [
      "Open the link, or paste it or the .envsift file contents.",
      "Check who sent it and whether the signature matches their GitHub keys.",
      "Load your private key file, enter its passphrase if it has one, then reveal, copy, download, or merge the result.",
    ],
    handles: [
      "OpenSSH ed25519 and RSA private keys, including passphrase-protected keys",
      "age identities created by envsift init",
      "Links, .envsift files, binary .age files, and armored age files",
      "Merging the decrypted variables into an existing .env",
    ],
    example:
      "envsift open 'https://envsift.damnlabs.com/o#v1....'\n\nor in the browser: load ~/.ssh/id_ed25519",
    faqs: [
      {
        question: "Is it safe to load my private key here?",
        answer:
          "The key is parsed in memory in this tab and never leaves it. If you prefer not to, use the shown envsift open command in your terminal instead.",
      },
      {
        question: "What does the signature status mean?",
        answer:
          "Links sent with envsift send --sign carry an SSH signature. EnvSift checks it against the sender's public keys on GitHub. Links made in the browser are unsigned.",
      },
      {
        question: "Why does my key not work?",
        answer:
          "The payload is encrypted to specific keys. Use a key whose public half is on your GitHub account, or ask the sender to encrypt it again.",
      },
    ],
    guide: "prevent-environment-configuration-drift",
    related: ["send", "request", "merge"],
  },
  request: {
    heading: "How to request API keys from a client",
    intro:
      "Turn an .env.example into a form link. Whoever fills it in encrypts the answers to your key in their browser and sends you back a link only you can open.",
    steps: [
      "Paste your .env.example and your GitHub username or age public key.",
      "Copy the request link and send it to the person who has the keys.",
      "Open the encrypted response they send back on the open page or with envsift open.",
    ],
    handles: [
      "Comments in .env.example shown as help next to each field",
      "Hidden inputs for secret-looking variables",
      "Answers encrypted to every key on your GitHub account",
      "Responses as links or .envsift files",
    ],
    example:
      "# Stripe dashboard > Developers > API keys\nSTRIPE_SECRET_KEY=\nPORT=3000\n\nResult: a form with two fields",
    faqs: [
      {
        question: "Does the request link contain any secrets?",
        answer:
          "No. It holds variable names, help text, and your public keys. Values are only ever typed into the form and encrypted before they leave the page.",
      },
      {
        question: "Does the other person need an account?",
        answer:
          "No account or install is needed to fill in the form. Only the requester needs an SSH or age key to open the response.",
      },
      {
        question: "Can someone else read the response?",
        answer:
          "Only the keys listed in the request can decrypt it. Check the fingerprints shown on the form if you received the request from someone you do not know.",
      },
    ],
    guide: "compare-env-and-env-example",
    related: ["open", "send", "example"],
  },
  handover: {
    heading: "How to hand over a project's environment",
    intro:
      "When a project changes hands, send its environment encrypted to the new owner and give them a checklist of the accounts and keys that need to move or be rotated.",
    steps: [
      "Paste the project's .env and the client's GitHub username.",
      "Review the detected providers and add notes to the checklist.",
      "Send the encrypted link and the markdown checklist together.",
    ],
    handles: [
      "Provider detection from variable names and key formats",
      "A markdown checklist ready for an issue, README, or email",
      "Encryption to every SSH key on the client's GitHub account",
      "Rotation reminders for secrets you keep access to",
    ],
    example:
      "## Stripe\n- [ ] Transfer the Stripe account or invite the client\n- [ ] Rotate STRIPE_SECRET_KEY after handover",
    faqs: [
      {
        question: "Does the checklist include secret values?",
        answer:
          "No. It lists variable names and providers only. Values travel only inside the encrypted link.",
      },
      {
        question: "Why rotate keys after a handover?",
        answer:
          "Anyone who had the old values can still use them. Rotating after the client takes over leaves them as the only holder.",
      },
      {
        question: "Which providers are detected?",
        answer:
          "EnvSift recognizes common providers from variable names and key formats, such as Stripe, AWS, GitHub, OpenAI, and database URLs. Anything else is listed under other variables.",
      },
    ],
    guide: "prevent-environment-configuration-drift",
    related: ["send", "request", "example"],
  },
}
