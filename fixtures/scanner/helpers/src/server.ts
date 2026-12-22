import { label, readFlag as flag, requireEnv, setEnv } from "./env"
import { getItem } from "./storage"

const url = requireEnv("DATABASE_URL") // reads: DATABASE_URL
const isOpen = flag("SIGN_UP_OPEN") // reads: SIGN_UP_OPEN
setEnv("TZ_NAME", "UTC")
start(url, isOpen, label("ENV_LABEL"), getItem("THEME_KEY"))
// requireEnv("COMMENTED_OUT")
