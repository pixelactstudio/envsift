import http from "node:http";

const databaseUrl = process.env.DATABASE_URL;

http.createServer((_req, res) => res.end(databaseUrl ? "ok" : "no db")).listen(8080);
