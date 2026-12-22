import { ConfigService } from "@nestjs/config"
import { NestFactory } from "@nestjs/core"
import { AppModule } from "./app.module"

async function bootstrap() {
  const app = await NestFactory.create(AppModule)
  const config = app.get(ConfigService)
  app.enableCors({ origin: config.get("CORS_ORIGIN") }) // reads: CORS_ORIGIN
  await app.listen(app.get(ConfigService).get<number>("PORT", 3000)) // reads: PORT
}
void bootstrap()
