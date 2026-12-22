import { useEffect, useRef, useState } from "react"
import type { MouseEvent } from "react"
import { Link } from "@tanstack/react-router"
import { MenuIcon } from "lucide-react"

import { GithubIcon } from "@/components/github-icon"
import { ThemeToggle } from "@/components/theme-toggle"
import { buttonVariants } from "@/components/ui/button"
import {
  NavigationMenu,
  NavigationMenuContent,
  NavigationMenuItem,
  NavigationMenuLink,
  NavigationMenuList,
  NavigationMenuTrigger,
} from "@/components/ui/navigation-menu"
import { SITE_CONFIG } from "@/constants/site"
import { SHARE_TOOLS, TOOLS } from "@/constants/tools"
import { cn } from "@/lib/utils"

function closeMobileMenu(event: MouseEvent<HTMLAnchorElement>) {
  event.currentTarget.closest("details")?.removeAttribute("open")
}

const PAGE_LINKS = [
  { to: "/agents", label: "AI agents", mobileLabel: "Use with AI agents" },
  { to: "/report", label: "Report", mobileLabel: "Open a report" },
  { to: "/cli", label: "CLI", mobileLabel: "EnvSift CLI" },
  { to: "/guides", label: "Guides", mobileLabel: "ENV guides" },
  { to: "/privacy", label: "Privacy", mobileLabel: "Privacy and methodology" },
] as const

type Tool = (typeof TOOLS | typeof SHARE_TOOLS)[number]

function ToolMenuLink({ tool }: { tool: Tool }) {
  return (
    <NavigationMenuLink
      render={
        <Link
          to={tool.to}
          data-ph-capture
          data-ph-capture-attribute-action="navigate"
          data-ph-capture-attribute-destination={tool.to}
          data-ph-capture-attribute-location="header_tools"
          data-ph-capture-attribute-tool={tool.id}
        />
      }
      className="items-start p-3"
      closeOnClick
    >
      <tool.icon className="mt-0.5" />
      <span>
        <span className="block font-medium">{tool.title}</span>
        <span className="mt-1 block text-[11px] leading-relaxed text-muted-foreground">
          {tool.description}
        </span>
      </span>
    </NavigationMenuLink>
  )
}

function MobileToolLink({ tool }: { tool: Tool }) {
  return (
    <Link
      to={tool.to}
      data-ph-capture
      data-ph-capture-attribute-action="navigate"
      data-ph-capture-attribute-destination={tool.to}
      data-ph-capture-attribute-location="mobile_menu"
      data-ph-capture-attribute-tool={tool.id}
      className="flex items-center gap-2 px-2 py-2 text-xs outline-none hover:bg-muted focus-visible:bg-muted data-[status=active]:bg-muted"
      onClick={closeMobileMenu}
    >
      <tool.icon className="size-4" />
      {tool.title}
    </Link>
  )
}

export function AppHeader() {
  const [menu, setMenu] = useState<string | null>(null)
  const closeTimer = useRef<number | undefined>(undefined)
  const mobileMenu = useRef<HTMLDetailsElement>(null)

  function cancelClose() {
    window.clearTimeout(closeTimer.current)
  }

  function queueClose() {
    cancelClose()
    closeTimer.current = window.setTimeout(() => setMenu(null), 200)
  }

  // A <details> menu stays open on outside taps and Escape unless told.
  useEffect(() => {
    function close(event: Event) {
      const details = mobileMenu.current
      if (!details?.open) return
      if (event instanceof KeyboardEvent) {
        if (event.key !== "Escape") return
        details.querySelector("summary")?.focus()
      } else if (details.contains(event.target as Node)) {
        return
      }
      details.open = false
    }
    document.addEventListener("keydown", close)
    document.addEventListener("pointerdown", close)
    return () => {
      document.removeEventListener("keydown", close)
      document.removeEventListener("pointerdown", close)
    }
  }, [])

  return (
    <header className="sticky top-0 z-40 h-14 border-b bg-background/90 backdrop-blur supports-[backdrop-filter]:bg-background/75 print:hidden">
      <div className="mx-auto flex h-full w-full max-w-7xl items-center gap-2 px-4 sm:px-6 lg:px-8">
        <Link
          to="/"
          className="mr-auto flex items-center gap-2.5 font-semibold tracking-tight"
          data-ph-capture
          data-ph-capture-attribute-action="navigate"
          data-ph-capture-attribute-destination="home"
          data-ph-capture-attribute-location="header"
        >
          <img src={SITE_CONFIG.logo} alt="" className="size-5" />
          <span>{SITE_CONFIG.name}</span>
        </Link>

        <NavigationMenu
          value={menu}
          onValueChange={setMenu}
          className="hidden md:flex"
        >
          <NavigationMenuList>
            <NavigationMenuItem value="tools">
              <NavigationMenuTrigger
                onPointerEnter={cancelClose}
                onPointerLeave={queueClose}
              >
                Tools
              </NavigationMenuTrigger>
              <NavigationMenuContent
                className="w-[34rem] p-2"
                onPointerEnter={cancelClose}
                onPointerLeave={queueClose}
              >
                <div className="grid grid-cols-2 gap-1">
                  {TOOLS.map((tool) => (
                    <ToolMenuLink key={tool.to} tool={tool} />
                  ))}
                </div>
                <p className="mt-2 border-t px-3 pt-3 pb-1 text-xs font-medium text-muted-foreground">
                  Share encrypted
                </p>
                <div className="grid grid-cols-3 gap-1">
                  {SHARE_TOOLS.map((tool) => (
                    <ToolMenuLink key={tool.to} tool={tool} />
                  ))}
                </div>
              </NavigationMenuContent>
            </NavigationMenuItem>
          </NavigationMenuList>
        </NavigationMenu>

        {PAGE_LINKS.map((page) => (
          <Link
            key={page.to}
            to={page.to}
            data-ph-capture
            data-ph-capture-attribute-action="navigate"
            data-ph-capture-attribute-destination={page.to.slice(1)}
            data-ph-capture-attribute-location="header"
            className={cn(
              buttonVariants({ variant: "ghost", size: "sm" }),
              "hidden data-[status=active]:bg-muted md:inline-flex"
            )}
          >
            {page.label}
          </Link>
        ))}

        <a
          href={SITE_CONFIG.github.url}
          target="_blank"
          rel="noreferrer"
          className={buttonVariants({ variant: "ghost", size: "icon" })}
          data-ph-capture
          data-ph-capture-attribute-action="navigate_external"
          data-ph-capture-attribute-destination="github"
          data-ph-capture-attribute-location="header"
        >
          <GithubIcon />
          <span className="sr-only">View {SITE_CONFIG.name} on GitHub</span>
        </a>

        <ThemeToggle />

        <details ref={mobileMenu} className="group relative md:hidden">
          <summary
            className={cn(
              buttonVariants({ variant: "ghost", size: "icon" }),
              "list-none [&::-webkit-details-marker]:hidden"
            )}
          >
            <MenuIcon />
            <span className="sr-only">Menu</span>
          </summary>
          <nav
            aria-label="Site"
            className="absolute top-[calc(100%+0.5rem)] right-0 z-50 max-h-[calc(100svh-4.5rem)] w-64 overflow-y-auto border bg-popover p-1 text-popover-foreground shadow-md"
          >
            <p className="px-2 py-2 text-xs text-muted-foreground">
              Developer tools
            </p>
            {TOOLS.map((tool) => (
              <MobileToolLink key={tool.to} tool={tool} />
            ))}
            <p className="mt-1 border-t px-2 pt-3 pb-2 text-xs text-muted-foreground">
              Share encrypted
            </p>
            {SHARE_TOOLS.map((tool) => (
              <MobileToolLink key={tool.to} tool={tool} />
            ))}
            <div className="mt-1 border-t pt-1">
              {PAGE_LINKS.map((page) => (
                <Link
                  key={page.to}
                  to={page.to}
                  data-ph-capture
                  data-ph-capture-attribute-action="navigate"
                  data-ph-capture-attribute-destination={page.to.slice(1)}
                  data-ph-capture-attribute-location="mobile_menu"
                  className="block px-2 py-2 text-xs outline-none hover:bg-muted focus-visible:bg-muted data-[status=active]:bg-muted"
                  onClick={closeMobileMenu}
                >
                  {page.mobileLabel}
                </Link>
              ))}
            </div>
          </nav>
        </details>
      </div>
    </header>
  )
}
