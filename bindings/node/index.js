'use strict';
module.exports = {
  ...require('./runtime'), // recipe, run and result handles
  ...require('./dist/authoring'), // writing a recipe, compiled from src/authoring.ts
  ...require('./dist/files'), // naming the files a run reads
};
