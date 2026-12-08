require("dotenv").config();

const express = require("express");

const app = express();
const port = process.env["PORT"] || 3000;
const { REDIS_URL, LOG_LEVEL = "info" } = process.env;

app.listen(port, () => console.log(`listening on ${port}`, REDIS_URL, LOG_LEVEL));
