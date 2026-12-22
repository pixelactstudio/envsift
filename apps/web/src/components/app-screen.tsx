/**
 * A screen of the terminal app, in the theme of the page. The pictures are
 * 1148x796, shown at half that or smaller.
 */
export function AppScreen({ name, alt }: { name: string; alt: string }) {
  return (
    <div className="w-full max-w-[574px] min-w-0 border">
      <img
        src={`/screens/tui-${name}-light.webp`}
        alt={alt}
        width={574}
        height={398}
        loading="lazy"
        className="h-auto w-full dark:hidden"
      />
      <img
        src={`/screens/tui-${name}-dark.webp`}
        alt={alt}
        width={574}
        height={398}
        loading="lazy"
        className="hidden h-auto w-full dark:block"
      />
    </div>
  )
}
