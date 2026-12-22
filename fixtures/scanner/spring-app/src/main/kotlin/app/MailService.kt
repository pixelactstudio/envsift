package app

const val BASE = "mail"

@Service
class MailService(
    @Value("\${SMTP_PASSWORD}") private val password: String, // reads: SMTP_PASSWORD
    @Value("${BASE}.host") private val host: String,
)
