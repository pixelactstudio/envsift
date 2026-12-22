package internal

type (
	// Settings of kelseyhightower/envconfig, go-envconfig, cleanenv, viper and go-flags.
	Settings struct {
		Secret string `envconfig:"session_secret" required:"true"` // reads: SESSION_SECRET
		Region string `env:"REGION, default=eu,us"`                // reads: REGION
		Listen string `env:"LISTEN,HTTP_LISTEN" env-default:":80"` // reads: LISTEN, HTTP_LISTEN
		Source string `mapstructure:"DB_SOURCE"`                   // reads: DB_SOURCE
		Label  string `mapstructure:"label"`
		Mail   Mail   `group:"mail" env-namespace:"SMTP"`
		Queue  Queue  `env:", prefix=QUEUE_"`
	}

	Mail struct {
		Host string `long:"host" env:"HOST"` // reads: SMTP_HOST
	}

	Queue struct {
		Name string `env:"NAME"` // reads: QUEUE_NAME
	}
)
