package app;

@Service
public class PayService {
    @Value("${STRIPE_SECRET_KEY}") // reads: STRIPE_SECRET_KEY
    private String key;

    @Value("${pay.currency}")
    private String currency;

    @Value("#{'${ALLOWED_ORIGINS:http://localhost:3000}'.split(',')}") // reads: ALLOWED_ORIGINS
    private List<String> origins;

    @Scheduled(cron = "${CLEANUP_CRON:0 0 3 * * *}") // reads: CLEANUP_CRON
    void cleanUp() {
        log.info("Set ${NOT_READ} first", System.getenv("HOSTNAME_SUFFIX")); // reads: HOSTNAME_SUFFIX
    }
}
