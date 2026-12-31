import { api } from './api';
import { createReviewPersistence } from './reviewPersistence.mjs';

export const reviewComments = createReviewPersistence({
  read: api.getReviewSetting,
  compareAndSwap: api.compareAndSwapReviewSetting,
});
